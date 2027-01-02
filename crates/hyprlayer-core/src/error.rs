use std::path::{Path, PathBuf};

use hyprlayer_models::MergeRefusal;

use crate::runtime::projects::MAX_PROJECT_ICON_MEGAPIXELS;
use crate::scripts::ScriptKind;
use crate::worktree::notes_guard;

const UNTRUSTED_CERT_REMEDY: &str = "Add your network's root certificate to the system trust store (restart the Hyprlayer server on Linux), or set SSL_CERT_FILE and restart the Hyprlayer server.";

fn untrusted_cert_remedy(detail: &str) -> String {
    match crate::runtime::ports::unusable_cert_file_note(detail) {
        Some(note) => format!("{UNTRUSTED_CERT_REMEDY} {note}."),
        None => UNTRUSTED_CERT_REMEDY.into(),
    }
}

fn merge_code(refusal: MergeRefusal) -> &'static str {
    match refusal {
        MergeRefusal::NoPr => "merge_no_pr",
        MergeRefusal::NotOpen => "merge_not_open",
        MergeRefusal::Draft => "merge_draft",
        MergeRefusal::NotInLine => "merge_not_in_line",
        MergeRefusal::BaseNotInLine => "merge_base_not_in_line",
        MergeRefusal::AboveBase => "merge_above_base",
        MergeRefusal::UnderTest => "merge_under_test",
        MergeRefusal::Merging => "merge_merging",
        MergeRefusal::ApprovalOutdated => "merge_approval_outdated",
        MergeRefusal::GithubQueue => "merge_github_queue",
        MergeRefusal::UserOnly => "merge_user_only",
        MergeRefusal::OtherRepository => "merge_other_repository",
    }
}

fn merge_remedy(refusal: MergeRefusal) -> Option<String> {
    match refusal {
        MergeRefusal::BaseNotInLine => Some("Put the pull request it sits on in the queue first."),
        MergeRefusal::Draft => Some("Mark it ready for review on GitHub."),
        MergeRefusal::ApprovalOutdated => Some("Look at the queue again."),
        MergeRefusal::GithubQueue => Some("Merge it through GitHub's merge queue."),
        MergeRefusal::UserOnly => Some("Ask the user to put it in the queue."),
        _ => None,
    }
    .map(String::from)
}

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("hyprlayer config not found at {path}")]
    ConfigMissing { path: PathBuf },

    #[error("hyprlayer config schema version {found} is newer than this app supports (max {max})")]
    ConfigVersionTooNew { found: u64, max: u64 },

    #[error("hyprlayer config is schema version {found} and needs migration to {required}")]
    ConfigNeedsMigration { found: u64, required: u64 },

    #[error("failed to parse hyprlayer config at {path}: {source}")]
    ConfigParse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error("required binary `{name}` was not found")]
    BinaryMissing { name: String },

    #[error("Codex is installed as {path}, but a new terminal can't run it as `{name}`.")]
    ToolHasNoCommand { name: String, path: String },

    #[error("`{name}` {found} is older than the minimum supported {min}")]
    BinaryTooOld {
        name: String,
        found: String,
        min: String,
    },

    #[error(fmt = fmt_exec)]
    Exec {
        program: String,
        exit: Option<i32>,
        stderr_tail: String,
    },

    #[error("`{program}` timed out after {seconds}s")]
    ExecTimeout { program: String, seconds: u64 },

    #[error("failed to parse output of `{program}`: {detail}")]
    OutputParse { program: String, detail: String },

    #[error("stored session event could not be decoded: {detail}")]
    SessionEventDecode { detail: String },

    #[error("session {session_id} already has a different event recorded at seq {seq}")]
    SessionSequenceConflict { session_id: String, seq: i64 },

    #[error("session {session_id} was rewound; the stream is now at epoch {epoch}")]
    SessionEpochAdvanced { session_id: String, epoch: u64 },

    #[error("Thoughts are not configured yet.")]
    ThoughtsNotConfigured,

    #[error("The thoughts repo at {path} is {state}, so it was not synced.")]
    ThoughtsUnsettled {
        path: String,
        state: String,
        remedy: String,
    },

    #[error("GitHub Copilot models are no longer supported")]
    OpencodeProviderUnsupported,

    #[error("Antigravity couldn't be checked: {detail}")]
    AntigravityUnchecked { detail: String },

    #[error("OpenCode provider `{provider}` is no longer supported")]
    OpencodeProviderKeyUnsupported { provider: String },

    #[error("OpenCode does not currently offer `{model}`")]
    OpencodeModelUnavailable { model: String },

    #[error("session {session_id} has no user turn #{user_turn}")]
    UserTurnNotFound { session_id: String, user_turn: u32 },

    #[error("No live session with id {session_id}")]
    SessionNotFound { session_id: String },

    #[error(fmt = fmt_start_crashes)]
    HarnessCrashedAtStart { binary: String, crashes: u32 },

    #[error("The session was stopped before it resumed.")]
    SessionStopped { session_id: String },

    #[error("The session's last {binary} process is still running, so no new one was started.")]
    HarnessStillRunning { binary: String },

    #[error(
        "{binary} could not take back those turns while a message was waiting, so nothing was rewound."
    )]
    RewindRefused { binary: String },

    #[error("session {session_id} is still working")]
    SessionBusy { session_id: String },

    #[error("session {session_id} must be archived before it is deleted")]
    SessionNotArchived { session_id: String },

    #[error("session {session_id} has run on its harness, so it can't move to another")]
    SessionLaunched { session_id: String },

    #[error("No goal with id {goal_id}")]
    GoalNotFound { goal_id: String },

    #[error("session {session_id} already has a goal running or paused")]
    GoalActive { session_id: String },

    #[error("{detail}")]
    GoalInvalid { detail: String },

    #[error("goal {goal_id} has already ended")]
    GoalFinished { goal_id: String },

    #[error("this session moved on: {missing_turns} newer turn(s) from another client")]
    StaleTranscript {
        session_id: String,
        rev: u64,
        committed_rev: u64,
        missing_turns: u64,
    },

    #[error("another Hyprlayer runtime is already using the profile at {path}")]
    RuntimeInUse { path: PathBuf },

    #[error("the runtime has already been started")]
    RuntimeAlreadyStarted,

    #[error("the runtime has been stopped")]
    RuntimeStopped,

    #[error("agent control is off")]
    AgentControlOff,

    #[error("agent control refused this: {detail}")]
    AgentControlDenied { detail: String },

    #[error("agent control refused this: a Lead's agents never run in its own workstream")]
    LeadOwnWorkstream,

    #[error("an agent limit was reached: {detail}")]
    AgentLimitReached { detail: String },

    #[error("The Lead Engineer is off.")]
    LeadDisabled,

    #[error("This project's Lead runs on {}.", harness.as_str())]
    LeadOtherEngine { harness: hyprlayer_models::Harness },

    #[error(
        "The Lead's permission mode is now higher than the one shown here, so your message was not sent."
    )]
    LeadModeHigher,

    #[error("The codex Lead could not start safely: {detail}")]
    LeadCodexGuard { detail: String },

    #[error(fmt = fmt_lead_too_old)]
    LeadTooOld {
        harness: hyprlayer_models::Harness,
        found: Option<String>,
        min: String,
    },

    #[error("The codex Lead can't use your codex sign-in. {detail}")]
    LeadCodexSignIn { detail: String },

    #[error("The Lead uses its own Codex sign-in on this computer, and it isn't signed in.")]
    LeadCodexSignedOut,

    #[error("Another git command holds the index lock of {path}, so nothing was committed")]
    LeadCommitBusy { path: String },

    #[error(
        "The Lead's {} script was refused: it can run files the Lead writes, and no OS sandbox \
         can confine it here ({why}).",
        .kind.as_str()
    )]
    LeadScriptUnconfined {
        kind: ScriptKind,
        why: crate::runtime::agent_control::Unconfined,
    },

    #[error("{path} is a folder project, so it has no Lead Engineer.")]
    LeadNeedsGit { path: String },

    #[error("The Lead Engineer runs on a branch, and {path} has a detached or unborn HEAD.")]
    LeadNeedsBranch { path: String },

    #[error("No queued item {id} in this project; the user may have removed it")]
    LeadQueueItemGone { id: String },

    #[error("{detail}")]
    LeadQueueInvalid { detail: String },

    #[error("{detail}")]
    LeadThreadInvalid { detail: String },

    #[error("The merge queue for {target} could not be read, so nothing in it merges: {detail}")]
    MergeLineUnreadable { target: String, detail: String },

    #[error("{detail}")]
    MergeRefused {
        refusal: MergeRefusal,
        detail: String,
    },

    #[error("{detail}")]
    WakeInvalid { detail: String },

    #[error("{detail}")]
    PtyControlFailed { detail: String },

    #[error("{detail}")]
    PromptAnswered { detail: String },

    #[error("{detail}")]
    PromptNotFound { detail: String },

    #[error("enter an API key first")]
    ApiKeyEmpty,

    #[error("{provider} produced no title")]
    TitleGenerationEmpty { provider: String },

    #[error("{detail}")]
    Opencode { detail: String },

    #[error("runtime migration ledger at {path} is not valid JSON: {detail}")]
    RuntimeMigrationLedgerInvalid { path: PathBuf, detail: String },

    #[error(
        "runtime migration ledger at {path} is version {found}, newer than this app supports (max {max})"
    )]
    RuntimeMigrationLedgerTooNew { path: PathBuf, found: u64, max: u64 },

    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("worktree has {0} uncommitted change(s)")]
    WorktreeDirty(u32),

    #[error("can't check the worktree for uncommitted changes: {detail}")]
    WorktreeUnreadable { detail: String },

    #[error("the project checkout has {count} uncommitted change(s)")]
    CheckoutDirty { count: u32 },

    #[error("won't discard `{path}`: {reason}")]
    DiscardRefused { path: String, reason: String },

    #[error("this checkout uses a sparse index, which Hyprlayer can't read")]
    SparseIndexUnsupported,

    #[error("branch `{branch}` has {count} unpushed/unmerged commit(s)")]
    WorktreeUnpushed { branch: String, count: u32 },

    #[error("unsafe or out-of-worktree path: {path}")]
    InvalidPath { path: String },

    #[error("failed to parse {path}: {message}")]
    RepoSettingsParse { path: PathBuf, message: String },

    #[error("failed to parse Omarchy palette at {path}: {message}")]
    OmarchyPaletteParse { path: PathBuf, message: String },

    #[error("{detail}")]
    ProfileInvalid { detail: String },

    #[error("profile \"{name}\" already exists")]
    ProfileExists { name: String },

    #[error("{detail}")]
    BranchPrefixInvalid { detail: String },

    #[error("A username is needed to set up thoughts.")]
    BootstrapUserRequired,

    #[error("{path} already exists")]
    RepoAlreadyExists { path: PathBuf, offer_remove: bool },

    #[error("{path} is not a directory")]
    PathNotADirectory { path: String },

    #[error("The thoughts location has to be a full path, not {path:?}.")]
    ThoughtsLocationInvalid { path: String },

    #[error("Windows only links to the thoughts folder {path} with Developer Mode turned on.")]
    ThoughtsNeedDeveloperMode { path: String },

    #[error("The drive {drive} can't hold links, so a project on it can't use your thoughts.")]
    ProjectDriveCannotLink { drive: String },

    #[error(
        "{path:?} can't be used: a part after ~ names a drive, which would replace the home folder."
    )]
    PathLeavesHome { path: String },

    #[error("The storage location has to be a full path, not {path:?}.")]
    StoragePathInvalid { path: String },

    #[error("{path} is a bare git repository")]
    BareRepo { path: String },

    #[error("{path} is already added as a {existing_kind} project.")]
    ProjectKindConflict {
        path: String,
        existing_kind: &'static str,
    },

    #[error("{path} is a git repository.")]
    FolderIsGitRepo { path: String },

    #[error("{path} is a git repository Hyprlayer can't open: {detail}")]
    RepoUnreadable {
        path: String,
        detail: String,
        not_owned: bool,
    },

    #[error("A repository URL is required.")]
    RepoUrlRequired,

    #[error("Couldn't derive a project name from {url}.")]
    RepoNameUndeducible { url: String },

    #[error("A project name is required.")]
    ProjectNameRequired,

    #[error("`{name}` can't be used as a folder name.")]
    ProjectNameInvalid { name: String },

    #[error("`{name}` can't be used as a GitHub repository name.")]
    GithubNameInvalid { name: String },

    #[error("This repository already points at {origin}.")]
    GithubOriginExists { origin: String },

    #[error("{}", .0.message)]
    GithubOperation(crate::repos::GithubFailure),

    #[error(fmt = fmt_active_workstreams)]
    ActiveWorkstreams { count: usize },

    #[error("No workstream with id {id}")]
    WorkstreamNotFound { id: String },

    #[error("Workstreams need a title.")]
    WorkstreamTitleRequired,

    #[error("{path} is no longer a directory.")]
    WorkstreamFolderMissing { path: String },

    #[error("This project is a git repository, so its workstreams need a branch.")]
    WorkstreamModeNeedsBranch,

    #[error("Pick a branch to start the {mode} workstream from.")]
    WorkstreamNeedsBranch { mode: &'static str },

    #[error("`{branch}` is not a local or remote branch.")]
    WorkstreamBranchInvalid { branch: String },

    #[error("This project already has an in-place workstream.")]
    InplaceWorkstreamExists,

    #[error("`{branch}` is not checked out in a worktree of this project.")]
    WorktreeNotFound { branch: String },

    #[error("{path} is already the worktree of {title}.")]
    WorktreeAlreadyAttached { path: String, title: String },

    #[error("The Archive script failed. Fix it and retry, or skip it to archive anyway.")]
    ArchiveScriptFailed,

    #[error("{title} was not archived: {cause}. It stays active{kept}.")]
    ArchiveRolledBack {
        title: String,
        cause: String,
        kept: String,
    },

    #[error("{title} is archived, so nothing starts in it.")]
    WorkstreamArchived { title: String },

    #[error(fmt = fmt_script_empty)]
    ScriptEmpty { kind: ScriptKind },

    #[error("{title} is not archived.")]
    WorkstreamNotArchived { title: String, actionable: bool },

    #[error("The backup directory for this workstream is gone ({path}).")]
    WorkstreamArchiveMissing { path: String },

    #[error("Something is already at {path}.")]
    WorkstreamRestoreTargetOccupied { path: String },

    #[error("Can't restore to {path}: {reason}.")]
    WorkstreamRestoreTargetInvalid { path: String, reason: String },

    #[error("This workstream runs in a plain folder, so it has no thoughts links.")]
    WorkstreamFolderNoThoughts,

    #[error("The worktree for this workstream is missing ({path}).")]
    WorkstreamWorktreeMissing { path: String },

    #[error(transparent)]
    NotesUnprotected(#[from] notes_guard::Unprotected),

    #[error("{} should be a link to your notes, but files of yours are there.", .path.display())]
    NotesInTheWay { path: PathBuf },

    #[error("The notes in {} are missing, so nothing was created.", .root.join(.folder).components().collect::<PathBuf>().display())]
    NotesMissing { root: PathBuf, folder: String },

    #[error("{} can't be read, so nothing was created: {reason}.", .path.display())]
    NotesUnreadable { path: PathBuf, reason: String },

    #[error("The notes repository in {} uses a sparse index, which Hyprlayer can't read, so nothing was created.", .path.display())]
    NotesSparseIndex { path: PathBuf },

    #[error("{path} is not a git repository")]
    NotAGitRepo { path: String },

    #[error("{} {}.", .path.display(), if *.cloned { "was cloned, but it isn't a thoughts repository" } else { "isn't a thoughts repository" })]
    NotAThoughtsRepo {
        path: PathBuf,
        missing: String,
        cloned: bool,
    },

    #[error("The document changed on disk since you opened it.")]
    DocConflict,

    #[error("Document is not in the thoughts index: {id}")]
    DocNotIndexed { id: String },

    #[error("document was written but not indexable")]
    DocNotIndexable,

    #[error("{path} is not inside any configured thoughts root")]
    DocOutsideRoots { path: String },

    #[error("{path} already exists")]
    DocExists { path: String },

    #[error("No hyprlayer project is mapped at {path}")]
    ProjectNotFound { path: String },

    #[error("The {backend} backend has no local document tree to create files in.")]
    BackendNotFilesystem { backend: String },

    #[error("No thoughts repository is configured.")]
    ThoughtsRepoMissing,

    #[error("The {backend} backend does not sync through a git repository.")]
    BackendNotGit { backend: String },

    #[error("Agent file {} is larger than {} MiB.", .path.display(), max_bytes / (1024 * 1024))]
    AgentFileTooLarge { path: PathBuf, max_bytes: u64 },

    #[error("Agent file {}: {detail}", .path.display())]
    AgentFileMalformed { path: PathBuf, detail: String },

    #[error("This agent file changed on disk since you opened it.")]
    AgentFileConflict { path: PathBuf },

    #[error("Agent file {} is read-only and cannot be modified.", .path.display())]
    AgentFileReadOnly { path: PathBuf },

    #[error("The agent \"{name}\" could not be found, so the chat did not start.")]
    ChatAgentMissing { name: String },

    #[error("The agent \"{name}\" has a broken file, so the chat did not start: {detail}")]
    ChatAgentMalformed { name: String, detail: String },

    #[error("The agent \"{name}\" is a draft and cannot start a chat.")]
    ChatAgentDraft { name: String },

    #[error("The agent \"{name}\" sets rules or protections that chats cannot enforce yet.")]
    ChatAgentProtectionsUnsupported { name: String },

    #[error("{detail}")]
    ChatAgentProtectionUnsupported {
        name: String,
        protection: hyprlayer_models::AgentProtectionKind,
        harness: hyprlayer_models::Harness,
        detail: String,
    },

    #[error("{detail}")]
    ChatAgentRuleUntranslatable {
        name: String,
        harness: hyprlayer_models::Harness,
        pattern: String,
        detail: String,
    },

    #[error("The sandbox for \"{name}\" on {} could not start: {detail}", .harness.display_name())]
    ChatAgentSandboxUnavailable {
        name: String,
        harness: hyprlayer_models::Harness,
        detail: String,
    },

    #[error("{detail}")]
    ChatAgentClaudeSettingsConflict { detail: String },

    #[error(
        "The agent \"{name}\" uses bypass permissions, which is only allowed inside a git worktree."
    )]
    ChatAgentBypassOutsideWorktree { name: String },

    #[error("{detail}")]
    AgentBundleUpdateFailed { detail: String },

    #[error("These agent files may have been edited, and this would replace them: {}", .paths.join(", "))]
    AgentFilesEdited { paths: Vec<String> },

    #[error(
        "The installed agent files are missing, may have been edited or can't be read, so conflicts can't be settled yet."
    )]
    AgentFilesNeedReinstall,

    #[error(
        "Hyprlayer couldn't check whether you edited any agent files, so nothing was changed. {detail}"
    )]
    AgentFilesUnchecked { detail: String },

    #[error("Bundle versions require both Claude Code and Codex to be provisioned.")]
    AgentBundleNotManageable,

    #[error("No agent bundle is published for version {version}.")]
    AgentBundleVersionUnavailable { version: String },

    #[error("That file is too large to be a prompt export.")]
    PromptsFileTooLarge,

    #[error("That attachment is too large to read.")]
    AttachmentTooLarge,

    #[error("An image icon is set by uploading the image.")]
    ProjectIconNeedsUpload,

    #[error("That image is too large to use as an icon.")]
    ProjectIconTooLarge,

    #[error("That image's dimensions are too large to use as an icon.")]
    ProjectIconTooManyPixels,

    #[error("The project's icon changed while the image uploaded.")]
    ProjectIconStale,

    #[error("That file isn't a PNG or JPEG image.")]
    ProjectIconUnsupported,

    #[error("Couldn't read {path}: {detail}")]
    PromptsFileUnreadable { path: String, detail: String },

    #[error("{detail}")]
    PromptsFileInvalid { detail: String },

    #[error("The prompt file changed on disk after it was previewed.")]
    PromptsSourceChanged,

    #[error("That isn't a GitHub repository or skill link.")]
    SkillSourceInvalid { input: String },

    #[error("Couldn't reach the skill source.")]
    SkillFetchFailed { detail: String },

    #[error("The skill source refused the request (HTTP {status}).")]
    SkillSourceRefused { status: u16, detail: String },

    #[error("That isn't a valid GitHub owner name.")]
    SkillOwnerInvalid,

    #[error("{detail}")]
    SkillNotFoundInSource { detail: String },

    #[error("That skill is too large to install ({files} files).")]
    SkillTooLarge { files: usize, bytes: u64 },

    #[error("{name} isn't a valid skill name.")]
    SkillNameInvalid { name: String },

    #[error("/{name} is already a Hyprlayer stage command.")]
    SkillNameReserved { name: String },

    #[error("A skill named {name} already exists there.")]
    SkillNameTaken { name: String, installed: bool },

    #[error("That preview expired.")]
    SkillPreviewExpired,

    #[error("The fetched files changed after the preview.")]
    SkillContentChanged,

    #[error("{name} wasn't installed from a skill source.")]
    SkillNotInstalled { name: String },

    #[error("No agents were picked for this skill.")]
    SkillTargetsEmpty,

    #[error("That sign-in attempt is no longer current.")]
    AccountSignInStale,

    #[error("GitHub sign-in didn't finish.")]
    AccountSignInFailed { detail: String },

    #[error("GitHub sign-in timed out.")]
    AccountSignInTimedOut,

    #[error("Sign-in was cancelled.")]
    AccountSignInCancelled,

    #[error("Sign-in needs port {ports} free.")]
    AccountPortsBusy { ports: String },

    #[error("Couldn't reach Hyprlayer Cloud.")]
    AccountUnreachable { detail: String },

    #[error("Node.js (npm) isn't installed, so OpenCode can't be installed automatically.")]
    NpmMissing,

    #[error("Couldn't install OpenCode via npm. {detail}")]
    OpencodeInstallFailed { detail: String },

    #[error(
        "`opencode` {found} is not supported; hyprlayer runs OpenCode 2 (@opencode/cli 2.4 or later)."
    )]
    OpencodeUnsupported { found: String },

    #[error("That install method isn't available on this platform.")]
    CliInstallUnsupported,

    #[error("The hyprlayer CLI is updating right now.")]
    CliUpdating,

    #[error("{}", fmt_cli_busy(.activity.as_deref()))]
    CliBusy { activity: Option<String> },

    #[error("Adding the project was cancelled.")]
    ProjectAddCancelled,

    #[error(
        "Hyprlayer couldn't keep the notes mapping for {} because another hyprlayer command overwrote the config.",
        path.display()
    )]
    ProjectMappingLost { path: PathBuf },

    #[error("{action} is not available while connected to the remote host {host}.")]
    RemoteUnsupported { action: String, host: String },

    #[error("This workstream runs in a plain folder, so it has no branches or PRs.")]
    WorkstreamFolderNoGit,

    #[error("The branch {branch} can't be renamed any more; rename the workstream without it.")]
    BranchRenameBlocked { branch: String },

    #[error(fmt = fmt_pr_not_found)]
    PrNotFound { pr_number: u32, detail: String },

    #[error(
        "HEAD is detached and this workstream's PR isn't known yet, so there is nothing to merge. Finish or abort the rebase first."
    )]
    PrUnknownWhileDetached,

    #[error("No review comment with id {id}")]
    ReviewCommentNotFound { id: String },

    #[error("No review note with id {id}")]
    ReviewNoteNotFound { id: String },

    #[error("This comment was already sent, so it can't be edited or deleted.")]
    ReviewCommentLocked,

    #[error("A comment needs some text.")]
    ReviewCommentEmpty,

    #[error("A comment needs a line number, counting from 1.")]
    ReviewCommentLineInvalid,

    #[error("Round {round} of this review hasn't reached the agent yet.")]
    ReviewRoundUndelivered { round: u32 },

    #[error("No change request round {round} in this review")]
    ReviewRoundNotFound { round: u32 },

    // Keeps the legacy `internal` code (v0.7 envelope, pinned by the workstreams
    // fixture), like TerminalCommandEmpty below.
    #[error("base branch cannot be empty")]
    WorkstreamBaseBranchEmpty,

    // Keeps the legacy `internal` code (v0.7 envelope, pinned by the terminals
    // fixture): commands/terminal.rs's agent_open guard predates a domain-specific
    // code and this reproduces it exactly rather than inventing a new one.
    #[error("multiplexer engine command is empty")]
    TerminalCommandEmpty,

    #[error("{original}")]
    RollbackFailed {
        original: Box<CoreError>,
        path: PathBuf,
        reason: String,
    },

    #[error("could not patch frontmatter: {0}")]
    Frontmatter(#[from] crate::docs::frontmatter::FmError),

    #[error(transparent)]
    Io(#[from] std::io::Error),
}

fn missing_git_identity(stderr: &str) -> Option<&'static str> {
    ["user.name", "user.email"]
        .into_iter()
        .find(|key| stderr.contains(&format!("config value '{key}' was not found")))
}

fn thoughts_sync_remedy(stderr: &str) -> Option<String> {
    let behind = ["[rejected]", "non-fast-forward", "fetch first"]
        .iter()
        .any(|m| stderr.contains(m));
    let locked = ["index is locked", "index.lock"]
        .iter()
        .any(|m| stderr.contains(m));
    let lock = stderr
        .split_once("Unable to create '")
        .and_then(|(_, rest)| rest.split_once("': File exists"))
        .map(|(lock, _)| lock);
    match () {
        _ if lock.is_some_and(|lock| notes_guard::is_guard_lock(Path::new(lock))) => {
            Some(notes_guard::LEAVE_LOCK.into())
        }
        _ if locked => Some(format!(
            "Git's index lock{} in the thoughts repo is held, by a git still running there or one \
             that stopped early. If no git is running there, delete that file, then sync again.",
            lock.map(|lock| format!(" at {lock}")).unwrap_or_default()
        )),
        _ if missing_git_identity(stderr).is_some() => Some(
            "In a terminal, run `git config --global user.name \"Your Name\"` and \
             `git config --global user.email you@example.com`, then sync again."
                .into(),
        ),
        _ if stderr.contains("git pull --rebase") => Some(
            "Pull in the thoughts repo and resolve the conflict there, then sync again.".into(),
        ),
        _ if stderr.contains("git push failed") && behind => Some(
            "The remote has commits the thoughts repo lacks. Pull in the thoughts repo, then sync again."
                .into(),
        ),
        _ if stderr.contains("git push failed") => Some(
            "The thoughts remote refused the push. Fix what its message asks, then sync again."
                .into(),
        ),
        _ => None,
    }
}

fn fmt_exec(
    program: &str,
    exit: &Option<i32>,
    stderr_tail: &str,
    f: &mut std::fmt::Formatter<'_>,
) -> std::fmt::Result {
    let cleaned = crate::process::strip_msys_tmp_warning(stderr_tail);
    let detail = cleaned.trim();
    if !detail.is_empty() {
        return f.write_str(detail);
    }
    match exit {
        Some(code) => write!(f, "`{program}` failed with exit code {code}"),
        None => write!(f, "`{program}` was terminated"),
    }
}

fn fmt_start_crashes(
    binary: &str,
    crashes: &u32,
    f: &mut std::fmt::Formatter<'_>,
) -> std::fmt::Result {
    match crashes {
        0 | 1 => write!(f, "`{binary}` exited before it started."),
        n => write!(
            f,
            "`{binary}` exited before it started, {n} times in a row, so it was not started again."
        ),
    }
}

fn lead_harness_label(harness: hyprlayer_models::Harness) -> &'static str {
    match harness {
        hyprlayer_models::Harness::Claude => "Claude",
        hyprlayer_models::Harness::Codex => "Codex",
        hyprlayer_models::Harness::Antigravity => "Antigravity",
        hyprlayer_models::Harness::Opencode => "OpenCode",
    }
}

fn fmt_lead_too_old(
    harness: &hyprlayer_models::Harness,
    found: &Option<String>,
    min: &str,
    f: &mut std::fmt::Formatter<'_>,
) -> std::fmt::Result {
    let label = lead_harness_label(*harness);
    match found
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "unknown")
    {
        Some(found) => write!(
            f,
            "{label} {found} is too old for the Lead Engineer. It needs {min} or later."
        ),
        None => write!(
            f,
            "Could not read {label}'s version for the Lead Engineer. It needs {min} or later."
        ),
    }
}

fn fmt_active_workstreams(count: &usize, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(
        f,
        "This project still has {count} active workstream{}.",
        if *count == 1 { "" } else { "s" }
    )
}

fn fmt_script_empty(kind: &ScriptKind, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(
        f,
        "No {} script is configured for this project.",
        kind.as_str()
    )
}

fn fmt_pr_not_found(
    pr_number: &u32,
    detail: &str,
    f: &mut std::fmt::Formatter<'_>,
) -> std::fmt::Result {
    if detail.is_empty() {
        write!(f, "No pull request #{pr_number} found in this repository")
    } else {
        f.write_str(detail)
    }
}

impl CoreError {
    /// The envelope's message. `Display` keeps gh's own words, which the PR watcher matches on.
    pub fn message(&self) -> String {
        match self {
            CoreError::Exec {
                program,
                stderr_tail,
                ..
            } if program.contains("gh") && crate::repos::is_github_auth_failure(stderr_tail) => {
                "GitHub CLI isn't signed in.".into()
            }
            CoreError::Exec {
                program,
                stderr_tail,
                ..
            } if program == "hyprlayer" => missing_git_identity(stderr_tail)
                .map(|key| format!("Git's `{key}` isn't set, so the thoughts can't be committed."))
                .unwrap_or_else(|| self.to_string()),
            CoreError::AccountUnreachable { detail }
                if crate::runtime::ports::is_untrusted_certificate(detail) =>
            {
                "Couldn't reach Hyprlayer Cloud: its TLS certificate isn't trusted.".into()
            }
            CoreError::SkillFetchFailed { detail }
                if crate::runtime::ports::is_untrusted_certificate(detail) =>
            {
                "Couldn't reach the skill source: its TLS certificate isn't trusted.".into()
            }
            other => other.to_string(),
        }
    }

    pub fn remedy(&self) -> Option<String> {
        match self {
            CoreError::ConfigMissing { .. } => Some(
                "Run `hyprlayer thoughts init` in a repository, or add a project from the app to bootstrap the config.".into(),
            ),
            CoreError::ConfigVersionTooNew { .. } => {
                Some("Update the Hyprlayer app to a newer version.".into())
            }
            CoreError::ConfigNeedsMigration { .. } => Some(
                "Run any hyprlayer command in a terminal (e.g. `hyprlayer storage info`) to upgrade the config file. The app picks it up on the next launch.".into(),
            ),
            CoreError::BinaryMissing { name } => Some(match name.as_str() {
                "hyprlayer" => {
                    "Install the hyprlayer CLI: `brew install brightblock/tap/hyprlayer` (macOS) or `winget install BrightBlock.Hyprlayer` (Windows), or set its path in Settings.".into()
                }
                "claude" => {
                    "Install Claude Code from https://claude.com/claude-code, or set its path in Settings.".into()
                }
                "gh" => "Install the GitHub CLI from https://cli.github.com (optional: PRs degrade to browser links without it).".into(),
                "git" => "Install git (e.g. via Xcode Command Line Tools or https://git-scm.com).".into(),
                other => format!("Install `{other}` or set its path in Settings."),
            }),
            CoreError::BinaryTooOld { name, min, .. } => {
                Some(format!("Update `{name}` to version {min} or newer."))
            }
            CoreError::ToolHasNoCommand { .. } => {
                Some("Check that its folder is on your PATH, then try again.".into())
            }
            CoreError::CliUpdating => {
                Some("Wait a few seconds for the CLI update to finish, then try again.".into())
            }
            CoreError::CliBusy { .. } => {
                Some("Wait for that to finish, then try again.".into())
            }
            CoreError::ProjectAddCancelled => None,
            CoreError::ProjectMappingLost { .. } => Some(
                "Wait for any hyprlayer command running in a terminal to finish, then add the project again."
                    .into(),
            ),
            CoreError::WorkstreamWorktreeMissing { .. } => {
                Some("The worktree may have been deleted; archive this workstream.".into())
            }
            CoreError::NotesUnprotected(why) => Some(why.remedy()),
            CoreError::NotesInTheWay { .. } => {
                Some("Move its files somewhere safe, then repair the thoughts links.".into())
            }
            CoreError::NotesMissing { folder, .. } => Some(format!(
                "Reconnect the drive they are on, or run `git --literal-pathspecs restore -- \"{folder}\"` in the notes \
                 repository. If you deleted them on purpose, commit that there. Then try again."
            )),
            CoreError::NotesUnreadable { .. } => {
                Some("Check its drive and permissions, then try again.".into())
            }
            CoreError::Exec { program, stderr_tail, .. } if program == "hyprlayer" => {
                thoughts_sync_remedy(stderr_tail)
            }
            CoreError::Exec { program, stderr_tail, .. } => {
                if program.contains("gh") && crate::repos::is_github_auth_failure(stderr_tail) {
                    Some("Run `gh auth login` in a terminal.".into())
                } else {
                    None
                }
            }
            CoreError::WorktreeDirty(_) => Some(
                "Commit or discard the changes in the worktree first, or archive with 'discard changes'.".into(),
            ),
            // WHY: `sparse-checkout reapply` also turns it off, but deletes ignored files outside the checkout.
            CoreError::SparseIndexUnsupported | CoreError::NotesSparseIndex { .. } => Some(
                "Run `git config --worktree index.sparse false` there, then `git update-index --force-write-index`, and try again.".into(),
            ),
            CoreError::CheckoutDirty { .. } => Some(
                "Commit or discard the changes in the project checkout first, or start this workstream in a dedicated worktree instead.".into(),
            ),
            CoreError::WorktreeUnpushed { .. } => Some(
                "Push the branch (or merge it) first, or archive with 'discard changes' to drop the commits.".into(),
            ),
            CoreError::RepoSettingsParse { .. } => {
                Some("Fix the TOML syntax in .hyprlayer/settings.toml.".into())
            }
            CoreError::ProfileExists { .. } => {
                Some("Pick a different name, or select the existing profile.".into())
            }
            CoreError::BranchPrefixInvalid { .. } => Some(
                "Use letters, digits, '-', '_' and '/' — for example `fix/` or `hotfix-`.".into(),
            ),
            CoreError::RuntimeInUse { .. } => Some(
                "Quit any other Hyprlayer window or headless process using this profile, then try again."
                    .into(),
            ),
            CoreError::RuntimeMigrationLedgerInvalid { .. } => Some(
                "Restore runtime-migrations.json from a backup, or delete it to let migrations rerun."
                    .into(),
            ),
            CoreError::RuntimeMigrationLedgerTooNew { .. } => {
                Some("Update Hyprlayer to a version that can read this profile.".into())
            }
            CoreError::ThoughtsNotConfigured => {
                Some("Add the repository as a project first.".into())
            }
            CoreError::ThoughtsUnsettled { remedy, .. } => Some(remedy.clone()),
            CoreError::AntigravityUnchecked { .. } => Some(
                "If the network is down, refresh once it is back. `agy models` in a terminal shows the same check."
                    .into(),
            ),
            CoreError::OpencodeProviderUnsupported => {
                Some("Choose a model from a supported OpenCode provider.".into())
            }
            CoreError::OpencodeProviderKeyUnsupported { .. } => {
                Some("Remove its saved credential from the provider list.".into())
            }
            CoreError::OpencodeModelUnavailable { .. } => Some(
                "Refresh the model list in Settings → OpenCode and pick a current model.".into(),
            ),
            CoreError::SessionNotFound { .. } => {
                Some("The session may have ended; start a new one.".into())
            }
            CoreError::HarnessCrashedAtStart { binary, .. } => Some(format!(
                "Check that `{binary}` runs and is signed in, then Retry."
            )),
            CoreError::HarnessStillRunning { .. } => Some("Retry in a moment.".into()),
            CoreError::RewindRefused { .. } => Some("Stop the agent, then rewind again.".into()),
            CoreError::SessionBusy { .. } => {
                Some("Wait for the agent to finish its turn, or stop it.".into())
            }
            CoreError::SessionNotArchived { .. } => Some("Archive the session first.".into()),
            CoreError::SessionLaunched { .. } => {
                Some("Start a new session to use another harness.".into())
            }
            CoreError::GoalNotFound { .. } => {
                Some("The goal ended with its session; start a new one.".into())
            }
            CoreError::GoalActive { .. } => Some("Stop or finish the session's goal first.".into()),
            CoreError::GoalFinished { .. } => Some(
                "Start a new goal, or raise the limit that was hit and resume.".into(),
            ),
            CoreError::StaleTranscript { .. } => {
                Some("Pull the new turns, then send again.".into())
            }
            CoreError::AgentControlOff => {
                Some("Turn on agent access in Settings → Agent access.".into())
            }
            CoreError::AgentControlDenied { .. } => {
                Some("Ask the user to do this in Hyprlayer.".into())
            }
            CoreError::PromptAnswered { .. } | CoreError::PromptNotFound { .. } => {
                Some("Call read_prompt to see what the agent is asking now.".into())
            }
            CoreError::LeadOwnWorkstream => Some(
                "Call create_workstream first, then spawn_agent with its workstream_id.".into(),
            ),
            CoreError::AgentLimitReached { .. } => Some(
                "Ask the user to step in, or to raise that limit in Settings → Agent access. The Lead's own Max live agents is in Settings → Lead Engineer."
                    .into(),
            ),
            CoreError::LeadDisabled => Some(
                "Turn on Start a Lead on every project in Settings → Lead Engineer.".into(),
            ),
            CoreError::LeadOtherEngine { .. } => Some(
                "Pick one of its models, or change the engine in Settings → Lead Engineer.".into(),
            ),
            CoreError::LeadModeHigher => {
                Some("Check the permission mode in the status bar, then send again.".into())
            }
            CoreError::LeadCodexGuard { .. } => Some(
                "Use codex 0.174.0 or later with agent access on, or choose claude in Settings → Lead Engineer.".into(),
            ),
            CoreError::LeadTooOld { harness, min, .. } => Some(format!(
                "Update {} to version {min} or later, or pick another engine in Settings → Lead Engineer.",
                lead_harness_label(*harness)
            )),
            CoreError::LeadCodexSignIn { .. } => Some(
                "A claude Lead works without it: choose claude in Settings → Lead Engineer.".into(),
            ),
            CoreError::LeadCodexSignedOut => {
                Some("Sign in to Codex for the Lead, then send again.".into())
            }
            CoreError::LeadCommitBusy { .. } => Some(
                "Wait for that command to finish, then call commit_workstream again.".into(),
            ),
            CoreError::LeadScriptUnconfined { why, .. } => Some(why.remedy()),
            CoreError::LeadNeedsGit { .. } => None,
            CoreError::LeadQueueItemGone { .. } => {
                Some("Read the queue again; never start an item that left it.".into())
            }
            CoreError::LeadQueueInvalid { .. } | CoreError::LeadThreadInvalid { .. } => None,
            CoreError::MergeRefused { refusal, .. } => merge_remedy(*refusal),
            CoreError::MergeLineUnreadable { .. } => {
                Some("Update the Hyprlayer server on this host.".into())
            }
            CoreError::LeadNeedsBranch { .. } => Some(
                "Check out a branch that has a commit in the project's folder, then message the Lead again."
                    .into(),
            ),
            CoreError::NpmMissing => Some(
                "Install Node.js (it includes npm) and click Refresh, or install OpenCode with \
                 Scoop (scoop install opencode), Chocolatey (choco install opencode), or WSL. \
                 You can also use Locate… to point at an existing opencode.exe."
                    .into(),
            ),
            CoreError::OpencodeUnsupported { .. } => {
                Some("Install @opencode/cli 2.4 or later.".into())
            }
            CoreError::OpencodeInstallFailed { .. } => Some(
                "Install Node.js/npm, or install OpenCode with Scoop \
                 (scoop install opencode), Chocolatey (choco install opencode), or WSL. \
                 then click Refresh. You can also use Locate… to point at an existing \
                 opencode.exe."
                    .into(),
            ),
            CoreError::RemoteUnsupported { host, .. } => Some(format!(
                "Do this on {host} directly, or connect to the local server."
            )),
            CoreError::BootstrapUserRequired => Some(
                "Enter the username your thought documents should be attributed to.".into(),
            ),
            CoreError::ThoughtsLocationInvalid { .. } => {
                Some("Pick the folder, or type a full path such as ~/thoughts.".into())
            }
            CoreError::ThoughtsNeedDeveloperMode { .. } => Some(
                "Turn on Developer Mode in Windows Settings, or use a thoughts folder on one of this computer's own drives.".into(),
            ),
            CoreError::ProjectDriveCannotLink { .. } => {
                Some("Move the project to a drive formatted as NTFS.".into())
            }
            CoreError::PathLeavesHome { .. } | CoreError::StoragePathInvalid { .. } => {
                Some("Type a folder under ~, such as ~/worktrees, or a full path.".into())
            }
            CoreError::RepoAlreadyExists { offer_remove, .. } => Some(if *offer_remove {
                "Remove it first, or choose a different name or location.".into()
            } else {
                "Choose a different name or location.".into()
            }),
            CoreError::BareRepo { .. } => Some(
                "Choose a normal working copy instead. Worktrees can't be created from a bare repo."
                    .into(),
            ),
            CoreError::ProjectKindConflict { existing_kind, .. } => {
                Some(if *existing_kind == "local folder" {
                    "Remove the project first, then re-add it as a repository.".into()
                } else {
                    "Remove the project first, then re-add it as a folder.".into()
                })
            }
            CoreError::FolderIsGitRepo { .. } => Some(
                "Add it as a repository instead, so it keeps its branches and thoughts.".into(),
            ),
            CoreError::RepoUnreadable {
                path,
                not_owned: true,
                ..
            } => Some(format!(
                "Git refuses repositories owned by another user. If you trust this one, run \
                 `git config --global --add safe.directory '{path}'`, then add it again."
            )),
            CoreError::RepoUnreadable { .. } => Some(
                "Hyprlayer can't read this repository's format, such as a partial (blobless) \
                 clone or reftable refs. Add a full clone of it instead."
                    .into(),
            ),
            CoreError::RepoNameUndeducible { .. } => {
                Some("Add an explicit name, or check the URL.".into())
            }
            CoreError::ProjectNameInvalid { .. } => {
                Some("Use a plain name, with no slashes.".into())
            }
            CoreError::GithubNameInvalid { .. } => {
                Some("Use letters, digits, dots, dashes or underscores.".into())
            }
            CoreError::GithubOriginExists { .. } => {
                Some("Remove or repoint the `origin` remote first, then publish again.".into())
            }
            CoreError::GithubOperation(failure) => failure.remedy.clone(),
            CoreError::ActiveWorkstreams { .. } => {
                Some("Archive its workstreams first, then remove the project.".into())
            }
            CoreError::WorkstreamFolderMissing { .. } => Some(
                "The folder was moved or deleted. Remove the project and re-add it.".into(),
            ),
            CoreError::WorkstreamModeNeedsBranch => {
                Some("Pick a branch, or create a new one.".into())
            }
            CoreError::WorkstreamBranchInvalid { .. } => {
                Some("Pick a branch from the list, or create a new one.".into())
            }
            CoreError::InplaceWorkstreamExists => Some(
                "Archive it first, or create the workstream in a dedicated worktree.".into(),
            ),
            CoreError::WorktreeNotFound { .. } => {
                Some("Reopen the dialog to see where the branch is checked out now.".into())
            }
            CoreError::WorktreeAlreadyAttached { .. } => {
                Some("Open that workstream instead.".into())
            }
            CoreError::ArchiveScriptFailed => {
                Some("Re-run archive, or choose Skip to archive without the script.".into())
            }
            CoreError::ArchiveRolledBack { .. } => {
                Some("Fix the cause, then archive again.".into())
            }
            CoreError::WorkstreamArchived { .. } => {
                Some("Restore the workstream to start agents in it.".into())
            }
            CoreError::ScriptEmpty { .. } => {
                Some("Add commands in Project Settings → Scripts.".into())
            }
            CoreError::WorkstreamNotArchived { actionable, .. } => {
                actionable.then(|| "Archive it first.".to_string())
            }
            CoreError::WorkstreamArchiveMissing { .. } => {
                Some("Delete the archived row to remove it from the list.".into())
            }
            CoreError::WorkstreamRestoreTargetOccupied { .. } => Some(
                "Restore it somewhere else, or move what is there and try again.".into(),
            ),
            CoreError::WorkstreamRestoreTargetInvalid { .. } => {
                Some("Choose an absolute path outside the project and its worktrees.".into())
            }
            CoreError::NotAGitRepo { .. } => Some(
                "Choose a directory that contains a `.git` folder, or use \"Create new\" to initialise one."
                    .into(),
            ),
            CoreError::NotAThoughtsRepo {
                missing,
                cloned: false,
                ..
            } => Some(format!(
                "Pick another folder, or create a new one. If these are your notes, add the missing {missing} there and try again."
            )),
            CoreError::NotAThoughtsRepo { missing, .. } => Some(format!(
                "To clone another repository, delete that folder or choose another location. If these are your notes, add the missing {missing} there. Then open it as an existing folder."
            )),
            CoreError::RollbackFailed { path, reason, .. } => Some(format!(
                "{} could not be cleaned up ({reason}). Remove it manually before trying again.",
                path.display()
            )),
            CoreError::DocConflict => Some(
                "Reload the document to pick up the external changes, then re-apply yours.".into(),
            ),
            CoreError::DocNotIndexed { .. } => {
                Some("It may have been deleted or moved; refresh the library.".into())
            }
            CoreError::DocExists { .. } => Some("Pick a different title.".into()),
            CoreError::ProjectNotFound { .. } => {
                Some("Add the repository as a project first.".into())
            }
            CoreError::BackendNotFilesystem { .. } => {
                Some("Create the document in the backend's own app instead.".into())
            }
            CoreError::AgentFileConflict { .. } => {
                Some("Reopen the agent to load the file's latest contents.".into())
            }
            CoreError::ChatAgentMissing { .. } => {
                Some("Pick another agent, or remove it from your message.".into())
            }
            CoreError::ChatAgentMalformed { .. } => {
                Some("Fix the agent file in Workshop, or start without it.".into())
            }
            CoreError::ChatAgentDraft { .. } => {
                Some("Publish the agent in Workshop first, or start without it.".into())
            }
            CoreError::ChatAgentProtectionsUnsupported { .. } => {
                Some("Clear its rules, network and worktree limits in Workshop.".into())
            }
            CoreError::ChatAgentBypassOutsideWorktree { .. } => Some(
                "Start this chat in a git worktree, or pick a permission mode for this chat.".into(),
            ),
            CoreError::AgentBundleUpdateFailed { .. } => Some(
                "Check your network connection and try again. The CLI's own error is under \"Technical details\".".into(),
            ),
            CoreError::AgentFilesEdited { .. } => Some(
                "If another program has one open, close it and try again. Otherwise copy any you want to keep to a new name, then run `hyprlayer ai reinstall` in a terminal.".into(),
            ),
            CoreError::AgentFilesUnchecked { .. } => Some(
                "Try again. If it keeps failing, run `hyprlayer ai reinstall --force` in a terminal. It backs up files you may have edited.".into(),
            ),
            CoreError::AgentFilesNeedReinstall => Some(
                "Reinstall the agent files, then settle the conflicts. Files you may have edited are backed up first.".into(),
            ),
            CoreError::AgentBundleNotManageable => {
                Some("Update the Hyprlayer CLI, then run `hyprlayer ai reinstall`.".into())
            }
            CoreError::AgentBundleVersionUnavailable { .. } => Some(
                "Pick a version from the list. Installing an unlisted version would fall back to an unversioned bundle.".into(),
            ),
            CoreError::PromptsFileTooLarge => {
                Some("Choose a .hlprompts file exported from Hyprlayer.".into())
            }
            CoreError::ProjectIconNeedsUpload => {
                Some("Choose the image from the project's Icon settings.".into())
            }
            CoreError::ProjectIconTooLarge => Some("Choose a PNG or JPEG of 4 MB or less.".into()),
            CoreError::ProjectIconTooManyPixels => Some(format!(
                "Choose a smaller image (under about {MAX_PROJECT_ICON_MEGAPIXELS} megapixels)."
            )),
            CoreError::ProjectIconStale => Some("Choose the image again.".into()),
            CoreError::ProjectIconUnsupported => Some("Choose a PNG or JPEG image.".into()),
            CoreError::PromptsFileUnreadable { .. } => {
                Some("The file may be corrupted or not a Hyprlayer prompt export.".into())
            }
            CoreError::PromptsSourceChanged => {
                Some("Choose the file again to review what it holds now.".into())
            }
            CoreError::SkillSourceInvalid { .. } => {
                Some("Paste a github.com link or owner/repo.".into())
            }
            CoreError::SkillFetchFailed { detail }
                if crate::runtime::ports::is_untrusted_certificate(detail) =>
            {
                Some(untrusted_cert_remedy(detail))
            }
            CoreError::SkillFetchFailed { .. } => {
                Some("Check the link and your connection, then try again.".into())
            }
            CoreError::SkillNotFoundInSource { .. } => Some("Link to the skill's folder.".into()),
            CoreError::SkillNameInvalid { .. } => Some(
                "Use letters, numbers, hyphens or underscores, up to 64 characters.".into(),
            ),
            CoreError::SkillNameTaken {
                installed: true, ..
            } => Some("Remove it first.".into()),
            CoreError::SkillPreviewExpired | CoreError::SkillContentChanged => {
                Some("Preview the skill again.".into())
            }
            CoreError::SkillTargetsEmpty => {
                Some("Pick Claude Code, Codex & others, or both.".into())
            }
            CoreError::AccountSignInStale
            | CoreError::AccountSignInFailed { .. }
            | CoreError::AccountSignInTimedOut => Some("Sign in again.".into()),
            CoreError::AccountPortsBusy { .. } => {
                Some("Quit whatever is using it, then sign in again.".into())
            }
            CoreError::AccountUnreachable { detail }
                if crate::runtime::ports::is_untrusted_certificate(detail) =>
            {
                Some(untrusted_cert_remedy(detail))
            }
            CoreError::AccountUnreachable { .. } => {
                Some("Check your connection, then sign in again.".into())
            }
            CoreError::Frontmatter(crate::docs::frontmatter::FmError::InvalidRaw(_)) => {
                Some("Fix the YAML and save again.".into())
            }
            CoreError::Frontmatter(_) => Some(
                "Open the document in the Library and use Properties → Edit raw.".into(),
            ),
            CoreError::ReviewCommentLocked => Some("Reply to it instead.".into()),
            CoreError::ReviewRoundUndelivered { .. } => {
                Some("Resend it from the review, then submit again.".into())
            }
            _ => None,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            CoreError::ConfigMissing { .. } => "config_missing",
            CoreError::ConfigVersionTooNew { .. } => "config_version_too_new",
            CoreError::ConfigNeedsMigration { .. } => "config_needs_migration",
            CoreError::ConfigParse { .. } => "config_parse",
            CoreError::BinaryMissing { .. } => "binary_missing",
            CoreError::BinaryTooOld { .. } => "binary_too_old",
            CoreError::ToolHasNoCommand { .. } => "tool_has_no_command",
            CoreError::Exec { .. } => "exec_failed",
            CoreError::ExecTimeout { .. } => "exec_timeout",
            CoreError::OutputParse { .. } => "output_parse",
            CoreError::SessionEventDecode { .. } => "session_event_decode",
            CoreError::SessionSequenceConflict { .. } => "session_sequence_conflict",
            CoreError::SessionEpochAdvanced { .. } => "session_epoch_advanced",
            CoreError::ThoughtsNotConfigured => "config_missing",
            CoreError::ThoughtsUnsettled { .. } => "thoughts_unsettled",
            CoreError::AntigravityUnchecked { .. } => "antigravity_unchecked",
            CoreError::OpencodeProviderUnsupported => "opencode_provider_unsupported",
            CoreError::OpencodeProviderKeyUnsupported { .. } => "opencode_provider_unsupported",
            CoreError::OpencodeModelUnavailable { .. } => "opencode_model_unavailable",
            CoreError::UserTurnNotFound { .. } => "user_turn_not_found",
            CoreError::SessionNotFound { .. } => "session_not_found",
            CoreError::SessionStopped { .. } => "session_stopped",
            CoreError::HarnessCrashedAtStart { .. } => "harness_crashed_at_start",
            CoreError::HarnessStillRunning { .. } => "harness_still_running",
            CoreError::RewindRefused { .. } => "rewind_refused",
            CoreError::SessionBusy { .. } => "session_busy",
            CoreError::SessionNotArchived { .. } => "session_not_archived",
            CoreError::SessionLaunched { .. } => "session_launched",
            CoreError::GoalNotFound { .. } => "goal_not_found",
            CoreError::GoalActive { .. } => "goal_active",
            CoreError::GoalInvalid { .. } => "goal_invalid",
            CoreError::GoalFinished { .. } => "goal_finished",
            CoreError::StaleTranscript { .. } => "stale_transcript",
            CoreError::RuntimeInUse { .. } => "runtime_in_use",
            CoreError::RuntimeAlreadyStarted => "runtime_already_started",
            CoreError::RuntimeStopped => "runtime_stopped",
            CoreError::AgentControlOff => "agent_control_off",
            CoreError::AgentControlDenied { .. } => "agent_control_denied",
            CoreError::LeadOwnWorkstream => "agent_control_denied",
            CoreError::AgentLimitReached { .. } => "agent_limit_reached",
            CoreError::LeadDisabled => "lead_disabled",
            CoreError::LeadOtherEngine { .. } => "lead_other_engine",
            CoreError::LeadModeHigher => "lead_mode_higher",
            CoreError::LeadCommitBusy { .. } => "lead_commit_busy",
            CoreError::LeadCodexGuard { .. } => "lead_codex_guard",
            CoreError::LeadTooOld {
                harness: hyprlayer_models::Harness::Codex,
                ..
            } => "lead_codex_guard",
            CoreError::LeadTooOld { .. } => "binary_too_old",
            CoreError::LeadCodexSignIn { .. } => "lead_codex_sign_in",
            CoreError::LeadCodexSignedOut => "lead_codex_signed_out",
            CoreError::LeadScriptUnconfined { .. } => "lead_script_unconfined",
            CoreError::LeadNeedsGit { .. } => "lead_needs_git",
            CoreError::LeadNeedsBranch { .. } => "lead_needs_branch",
            CoreError::LeadQueueItemGone { .. } => "lead_queue_item_gone",
            CoreError::LeadQueueInvalid { .. } | CoreError::LeadThreadInvalid { .. } => {
                "invalid_arguments"
            }
            CoreError::WakeInvalid { .. } => "invalid_arguments",
            CoreError::MergeRefused { refusal, .. } => merge_code(*refusal),
            CoreError::MergeLineUnreadable { .. } => "merge_line_unreadable",
            CoreError::PtyControlFailed { .. } => "pty_control_failed",
            CoreError::PromptAnswered { .. } => "prompt_answered",
            CoreError::PromptNotFound { .. } => "prompt_not_found",
            CoreError::ApiKeyEmpty => "api_key_empty",
            CoreError::TitleGenerationEmpty { .. } => "title_generation_empty",
            CoreError::Opencode { .. } => "opencode",
            CoreError::RuntimeMigrationLedgerInvalid { .. } => "runtime_migration_ledger_invalid",
            CoreError::RuntimeMigrationLedgerTooNew { .. } => "runtime_migration_ledger_too_new",
            CoreError::Db(_) => "db",
            CoreError::WorktreeDirty(_) => "worktree_dirty",
            CoreError::WorktreeUnreadable { .. } => "worktree_unreadable",
            CoreError::CheckoutDirty { .. } => "checkout_dirty",
            CoreError::DiscardRefused { .. } => "discard_refused",
            CoreError::SparseIndexUnsupported => "sparse_index_unsupported",
            CoreError::WorktreeUnpushed { .. } => "worktree_unpushed",
            CoreError::InvalidPath { .. } => "invalid_path",
            CoreError::RepoSettingsParse { .. } => "repo_settings_parse",
            CoreError::OmarchyPaletteParse { .. } => "omarchy_palette_parse",
            CoreError::ProfileInvalid { .. } => "invalid_profile_name",
            CoreError::ProfileExists { .. } => "profile_exists",
            CoreError::BranchPrefixInvalid { .. } => "invalid_branch_prefix",
            CoreError::BootstrapUserRequired => "bootstrap_user_required",
            CoreError::RepoAlreadyExists { .. } => "repo_exists",
            CoreError::PathNotADirectory { .. } => "invalid_path",
            CoreError::ThoughtsLocationInvalid { .. } => "invalid_path",
            CoreError::ThoughtsNeedDeveloperMode { .. } => "thoughts_need_developer_mode",
            CoreError::ProjectDriveCannotLink { .. } => "project_drive_cannot_link",
            CoreError::PathLeavesHome { .. } => "invalid_path",
            CoreError::StoragePathInvalid { .. } => "invalid_path",
            CoreError::BareRepo { .. } => "bare_repo",
            CoreError::ProjectKindConflict { .. } => "project_kind_conflict",
            CoreError::FolderIsGitRepo { .. } => "folder_is_git_repo",
            CoreError::RepoUnreadable { .. } => "repo_unreadable",
            CoreError::RepoUrlRequired => "invalid_url",
            CoreError::RepoNameUndeducible { .. } => "invalid_url",
            CoreError::ProjectNameRequired => "invalid_name",
            CoreError::ProjectNameInvalid { .. } => "invalid_name",
            CoreError::GithubNameInvalid { .. } => "github_name_invalid",
            CoreError::GithubOriginExists { .. } => "origin_exists",
            CoreError::GithubOperation(failure) => failure.code,
            CoreError::ActiveWorkstreams { .. } => "active_workstreams",
            CoreError::WorkstreamNotFound { .. } => "workstream_not_found",
            CoreError::WorkstreamTitleRequired => "invalid_title",
            CoreError::WorkstreamFolderMissing { .. } => "folder_missing",
            CoreError::WorkstreamModeNeedsBranch => "invalid_mode",
            CoreError::WorkstreamNeedsBranch { .. } => "invalid_branch",
            CoreError::WorkstreamBranchInvalid { .. } => "invalid_branch",
            CoreError::InplaceWorkstreamExists => "inplace_exists",
            CoreError::WorktreeNotFound { .. } => "worktree_not_found",
            CoreError::WorktreeAlreadyAttached { .. } => "worktree_attached",
            CoreError::ArchiveScriptFailed => "archive_script_failed",
            CoreError::ArchiveRolledBack { .. } => "archive_rolled_back",
            CoreError::WorkstreamArchived { .. } => "workstream_archived",
            CoreError::ScriptEmpty { .. } => "script_empty",
            CoreError::WorkstreamNotArchived { .. } => "not_archived",
            CoreError::WorkstreamArchiveMissing { .. } => "archive_missing",
            CoreError::WorkstreamRestoreTargetOccupied { .. } => "restore_target_occupied",
            CoreError::WorkstreamRestoreTargetInvalid { .. } => "restore_target_invalid",
            CoreError::WorkstreamFolderNoThoughts => "folder_no_thoughts",
            CoreError::WorkstreamWorktreeMissing { .. } => "worktree_missing",
            CoreError::NotesUnprotected(_) => "notes_unprotected",
            CoreError::NotesInTheWay { .. } => "notes_in_the_way",
            CoreError::NotesMissing { .. } => "notes_missing",
            CoreError::NotesUnreadable { .. } => "notes_unreadable",
            CoreError::NotesSparseIndex { .. } => "notes_sparse_index",
            CoreError::NotAGitRepo { .. } => "not_a_git_repo",
            CoreError::NotAThoughtsRepo { .. } => "not_a_thoughts_repo",
            CoreError::DocConflict => "doc_conflict",
            CoreError::DocNotIndexed { .. } => "doc_not_found",
            // Not a doc-specific code: the v0.7 envelope for a document that
            // survived its write but produced no index entry is the generic
            // `internal`, pinned by the library fixture in app-errors.json.
            CoreError::DocNotIndexable => "internal",
            CoreError::DocOutsideRoots { .. } => "doc_outside_roots",
            CoreError::DocExists { .. } => "doc_exists",
            CoreError::ProjectNotFound { .. } => "project_not_found",
            CoreError::BackendNotFilesystem { .. } => "backend_not_filesystem",
            CoreError::ThoughtsRepoMissing => "backend_not_filesystem",
            CoreError::BackendNotGit { .. } => "backend_not_git",
            CoreError::AgentFileTooLarge { .. } => "agent_file_too_large",
            CoreError::AgentFileMalformed { .. } => "agent_file_malformed",
            CoreError::AgentFileConflict { .. } => "agent_file_conflict",
            CoreError::AgentFileReadOnly { .. } => "agent_file_read_only",
            CoreError::ChatAgentMissing { .. } => "chat_agent_missing",
            CoreError::ChatAgentMalformed { .. } => "chat_agent_malformed",
            CoreError::ChatAgentDraft { .. } => "chat_agent_draft",
            CoreError::ChatAgentProtectionsUnsupported { .. } => {
                "chat_agent_protections_unsupported"
            }
            CoreError::ChatAgentProtectionUnsupported { .. } => "chat_agent_protection_unsupported",
            CoreError::ChatAgentRuleUntranslatable { .. } => "chat_agent_rule_untranslatable",
            CoreError::ChatAgentSandboxUnavailable { .. } => "chat_agent_sandbox_unavailable",
            CoreError::ChatAgentClaudeSettingsConflict { .. } => {
                "chat_agent_claude_settings_conflict"
            }
            CoreError::ChatAgentBypassOutsideWorktree { .. } => {
                "chat_agent_bypass_outside_worktree"
            }
            CoreError::AgentBundleUpdateFailed { .. } => "agent_bundle_update_failed",
            CoreError::AgentBundleNotManageable => "agent_bundle_not_manageable",
            CoreError::AgentFilesEdited { .. } => "agent_files_edited",
            CoreError::AgentFilesNeedReinstall => "agent_files_need_reinstall",
            CoreError::AgentFilesUnchecked { .. } => "agent_files_unchecked",
            CoreError::AgentBundleVersionUnavailable { .. } => "agent_bundle_version_unavailable",
            CoreError::PromptsFileTooLarge => "prompts_file_too_large",
            CoreError::AttachmentTooLarge => "attachment_too_large",
            CoreError::ProjectIconNeedsUpload => "project_icon_needs_upload",
            CoreError::ProjectIconTooLarge => "project_icon_too_large",
            CoreError::ProjectIconTooManyPixels => "project_icon_too_many_pixels",
            CoreError::ProjectIconStale => "project_icon_stale",
            CoreError::ProjectIconUnsupported => "project_icon_unsupported",
            CoreError::PromptsFileUnreadable { .. } => "prompts_file_unreadable",
            CoreError::PromptsFileInvalid { .. } => "prompts_file_invalid",
            CoreError::PromptsSourceChanged => "prompts_source_changed",
            CoreError::SkillSourceInvalid { .. } => "skill_source_invalid",
            CoreError::SkillFetchFailed { .. } => "skill_fetch_failed",
            CoreError::SkillSourceRefused { .. } => "skill_source_refused",
            CoreError::SkillOwnerInvalid => "skill_owner_invalid",
            CoreError::SkillNotFoundInSource { .. } => "skill_not_found_in_source",
            CoreError::SkillTooLarge { .. } => "skill_too_large",
            CoreError::SkillNameInvalid { .. } => "skill_name_invalid",
            CoreError::SkillNameReserved { .. } => "skill_name_reserved",
            CoreError::SkillNameTaken { .. } => "skill_name_taken",
            CoreError::SkillPreviewExpired => "skill_preview_expired",
            CoreError::SkillContentChanged => "skill_content_changed",
            CoreError::SkillNotInstalled { .. } => "skill_not_installed",
            CoreError::SkillTargetsEmpty => "skill_targets_empty",
            CoreError::AccountSignInStale => "account_sign_in_stale",
            CoreError::AccountSignInFailed { .. } => "account_sign_in_failed",
            CoreError::AccountSignInTimedOut => "account_sign_in_timed_out",
            CoreError::AccountSignInCancelled => "account_sign_in_cancelled",
            CoreError::AccountPortsBusy { .. } => "account_ports_busy",
            CoreError::AccountUnreachable { .. } => "account_unreachable",
            CoreError::NpmMissing => "npm_missing",
            CoreError::OpencodeInstallFailed { .. } => "opencode_install_failed",
            CoreError::OpencodeUnsupported { .. } => "opencode_unsupported",
            CoreError::CliInstallUnsupported => "cli_install_unsupported",
            CoreError::CliUpdating => "cli_updating",
            CoreError::CliBusy { .. } => "cli_busy",
            CoreError::ProjectAddCancelled => "project_add_cancelled",
            CoreError::ProjectMappingLost { .. } => "project_mapping_lost",
            CoreError::RemoteUnsupported { .. } => "remote_unsupported",
            CoreError::WorkstreamFolderNoGit => "folder_no_git",
            CoreError::BranchRenameBlocked { .. } => "branch_rename_blocked",
            CoreError::PrNotFound { .. } => "pr_not_found",
            CoreError::PrUnknownWhileDetached => "pr_unknown_while_detached",
            CoreError::ReviewCommentNotFound { .. } => "review_comment_not_found",
            CoreError::ReviewNoteNotFound { .. } => "review_note_not_found",
            CoreError::ReviewCommentLocked => "review_comment_locked",
            CoreError::ReviewCommentEmpty => "review_comment_empty",
            CoreError::ReviewCommentLineInvalid => "review_comment_line_invalid",
            CoreError::ReviewRoundUndelivered { .. } => "review_round_undelivered",
            CoreError::ReviewRoundNotFound { .. } => "review_round_not_found",
            CoreError::WorkstreamBaseBranchEmpty => "internal",
            CoreError::TerminalCommandEmpty => "internal",
            CoreError::RollbackFailed { original, .. } => original.code(),
            CoreError::Frontmatter(_) => "frontmatter_patch",
            CoreError::Io(_) => "io",
        }
    }
}

fn fmt_cli_busy(activity: Option<&str>) -> String {
    match activity {
        Some(what) => format!("Hyprlayer is still {what}."),
        None => "Another task is using Hyprlayer's config right now.".into(),
    }
}

pub type Result<T, E = CoreError> = std::result::Result<T, E>;
