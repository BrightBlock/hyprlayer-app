//! Where the desktop used to compose git/fs helpers around a service call,
//! that composition now runs here, against the server's filesystem.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use hyprlayer_core::agents::{
    AgentContextFile, AgentFile, AgentMcpServer, AgentOverlay, HarnessCounts,
};
use hyprlayer_core::antigravity::AntigravityProbe;
use hyprlayer_core::branch_prefix::{self, BranchPrefix};
use hyprlayer_core::claude::{ClaudeProbe, PermissionMode};
use hyprlayer_core::codex::CodexProbe;
use hyprlayer_core::config::ThoughtsProfile;
use hyprlayer_core::docs::frontmatter::FmPatch;
use hyprlayer_core::gitops::{
    self, CommitEntry, DirEntry, FileSides, GitFileEntry, ThoughtsRepoStatus, WorktreeGitStatus,
};
use hyprlayer_core::hyprcli::{AiStatus, AiVersions, CliUpdateCheck, ConflictResolution};
use hyprlayer_core::index::{DocCounts, DocMeta, QueryResult, ThoughtQuery};
use hyprlayer_core::models::AgentCaller;
use hyprlayer_core::models::goal::{Goal, GoalDetail, GoalSpec};
use hyprlayer_core::models::session::QuestionAnswers;
use hyprlayer_core::models::{ProjectIcon, ReleaseNotes, SkillScope, SkillTarget};
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::opencode::config::{
    OpencodeAuthEntry, OpencodeSignInAttempt, OpencodeSignInMethod, OpencodeSignInStatus,
};
use hyprlayer_core::pr::{MergeMethod, PrLookup, PrStatus, PrSummary};
use hyprlayer_core::process::binaries::{BinaryKind, BinaryStatus};
use hyprlayer_core::repo_settings::{self, ScriptSettings};
use hyprlayer_core::repos::{GithubRepo, RepoPathStatus};
use hyprlayer_core::review;
use hyprlayer_core::review::diff::{ReviewFileList, ReviewFileSides};
use hyprlayer_core::runtime::account::{AccountStatus, SignInStart};
use hyprlayer_core::runtime::agent_control::{AgentIdentity, Cut};
use hyprlayer_core::runtime::agents::{BundleInstall, BundleReport, BundleStatus};
use hyprlayer_core::runtime::attachments::{ImportAttachmentRequest, SaveAttachmentRequest};
use hyprlayer_core::runtime::avatars::AvatarFormat;
use hyprlayer_core::runtime::cli_auto_update::CliAutoUpdateOutcome;
use hyprlayer_core::runtime::goals::{DeriveGoalRequest, GoalPatch, StartGoalRequest};
use hyprlayer_core::runtime::image_scale::ImageFit;
use hyprlayer_core::runtime::image_scale::ImageHold;
use hyprlayer_core::runtime::library::{
    CreateDocumentRequest, Document, FrontmatterEdit, RelatedLink,
};
use hyprlayer_core::runtime::projects::{
    BackendHealth, BootstrapResult, CloneProjectRequest, CreateProjectRequest, DirListing,
    GithubOwnersOutcome, ImportFolderRequest, ImportRepositoryRequest, ProjectInspection,
    ProjectView, PublishProjectRequest, RunOnboardingRequest, SyncThoughtsRequest,
    SyncThoughtsResult, ThoughtsProbe, ThoughtsSource,
};
use hyprlayer_core::runtime::prompts::{
    PromptExportRequest, PromptExportResult, PromptImportDecision, PromptImportPreview,
    PromptImportRequest, PromptImportResult,
};
use hyprlayer_core::runtime::providers::{ClaudeAuthStatus, OllamaStatus, ValidationSummary};
use hyprlayer_core::runtime::reviews::{
    AddReviewCommentRequest, ReviewComment, ReviewView, SetReviewFileViewedRequest,
    SubmitReviewRequest, SubmitReviewResult,
};
use hyprlayer_core::runtime::scripts::{
    RunLifecycleRequest, RunScriptRequest, ScriptOutputRequest, ScriptRuntimeRequest,
    ScriptSettingsRequest, StartedBy, StopScriptRequest,
};
use hyprlayer_core::runtime::session_images::SessionImageLookup;
use hyprlayer_core::runtime::sessions::{ActiveSession, SendContext};
use hyprlayer_core::runtime::settings_service::{
    CliInstallMethod, CliInstallMethodId, CliUpdateResult, ToolInstallMethods,
};
use hyprlayer_core::runtime::setup::{FolderProblem, SetupStatus};
use hyprlayer_core::runtime::terminals::{
    CaptureSessionRequest, CloseTerminalRequest, FocusTerminalRequest, MintCodexSessionRequest,
    ResizeAgentTerminalRequest, ResizeTerminalRequest, SessionExistsRequest, WriteTerminalRequest,
    default_shell,
};
use hyprlayer_core::runtime::workstreams::{
    ArchiveCleanupReport, ArchiveWorkstreamRequest, BranchRename, CreateWorkstreamRequest,
    HeadBranchObservation, ListWorkstreamsRequest, ProjectMemory, PurgeWorkstreamRequest,
    RenameWorkstreamRequest, ReprovisionWorkstreamRequest, RestoreWorkstreamRequest,
    UpdateWorkstreamRequest, WorkstreamBases, WorkstreamDocumentsRequest,
    WorkstreamPrStatusRequest,
};
use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::skill_sources::skills_sh::{
    SkillLeaderboardPage, SkillSearchResult, SkillsShView,
};
use hyprlayer_core::skill_sources::{
    SkillInstallPreview, SkillInstallReport, SkillLockStatus, SkillRestoreReport, SkillSourceInput,
    SkillUpdate, SkillfishCandidate,
};
use hyprlayer_core::skills::{self, AgentSkill, SkillAssetText, SkillFile, SlashCommand};
use hyprlayer_core::terminal::{RingReader, Viewer};
use hyprlayer_core::worktree::seed::SeedReport;
use hyprlayer_core::worktree::thoughts_links::{self, LinkStatus};
use hyprlayer_core::worktree::{self, PullOutcome};
use hyprlayer_core::{
    CoreError, Harness, HyprlayerRuntime, LogCursor, ProjectSource, ScriptKind, Session,
    SessionLogEntry, Stage, Workstream, WorkstreamDoc, WorktreeMode,
};
use hyprlayer_models::{
    AgentControlLevel, AgentSignal, AgentStatusReport, AgentWhoami, ArchiveReport, ChildWorkstream,
    ClaudeWorktreeAnswer, ClaudeWorktreeEvent, ClientRef, ContextBreakdown, HostStats,
    LeadCodexSignIn, LeadHandoverUpdate, LeadMemoryRequest, LeadMessage, LeadMessageDraft,
    LeadMessageReceipt, LeadPeer, LeadQueueItem, LeadReview, LeadReviewDecision, LeadSend,
    LeadThread, LeadThreadBrief, LeadView, LeadWriteScope, MergeApproval, MergeJoinPreview,
    MergeLine, MergePlace, MessageDelivery, PendingPrompt, PermissionDecision, PromptAnswer,
    PtyAgent, PtyControlOutcome, RevealTarget, ScreenPrompt, ScriptRuntime, SessionContext,
    SessionRev, SessionTurns, SpawnPtyAgentRequest, SpawnSessionRequest, SpawnedAgent,
    TerminalTheme, WaitOutcome, WaitUntil, Wake, WakeCondition,
};
use hyprlayer_proto::{StaleTranscript, WireError};

use crate::admission::Admission;
use crate::agent_access;
use crate::events::{Clients, Decoder, TRANSCRIPT_SYNC};
use crate::rpc::{
    AnnouncedClient, ArchivedWorkstreamView, CreatedProject, Dispatch, PromptContext, RepoAvatar,
    Request, ResolvedBranchPrefixes, Response, ScriptRefusal, SessionImage, WatchedSession,
    WorkstreamView, WorktreeFile,
};
use crate::running::RunningRequests;
use crate::streams::StreamState;

/// What a response frame is encoded from.
pub(crate) enum Answer {
    Response(Response),
    Base64 {
        envelope: Response,
        raw: Vec<u8>,
        hold: Option<ImageHold>,
    },
}

pub struct Server {
    runtime: Arc<HyprlayerRuntime>,
    streams: StreamState,
    clients: Clients,
    started_at: f64,
    /// Requests run concurrently; without this a stale union of watches could land last.
    worktree_watch: tokio::sync::Mutex<()>,
    admission: Admission,
    running: Arc<RunningRequests>,
}

/// How long `shutdown_when_idle` waits for admitted requests to finish before it answers busy.
const DRAIN: std::time::Duration = std::time::Duration::from_secs(1);

impl Server {
    pub fn new(runtime: Arc<HyprlayerRuntime>, clients: Clients) -> Self {
        Self {
            runtime,
            streams: StreamState::default(),
            clients,
            started_at: hyprlayer_core::store::now_ms(),
            worktree_watch: tokio::sync::Mutex::new(()),
            admission: Admission::default(),
            running: Arc::default(),
        }
    }

    pub(crate) fn started_at(&self) -> f64 {
        self.started_at
    }

    pub(crate) fn admission(&self) -> &Admission {
        &self.admission
    }

    pub(crate) fn running(&self) -> &Arc<RunningRequests> {
        &self.running
    }

    /// `idle_for_swap` on what this runtime holds now.
    async fn idle_for_swap(&self) -> Result<bool, WireError> {
        let sessions: Vec<Session> = self
            .runtime
            .sessions()
            .list_active()
            .await
            .wire()?
            .into_iter()
            .map(|a| Session {
                working: a.session.working || a.background_pending,
                ..a.session
            })
            .collect();
        let agents = self.runtime.terminals().list_pty_agents(None);
        let goals = self.runtime.goals().list(None, true).await.wire()?;
        Ok(hyprlayer_core::models::idle_for_swap(
            &sessions, &agents, &goals,
        ))
    }

    pub(crate) fn clients(&self) -> &Clients {
        &self.clients
    }

    pub(crate) fn runtime(&self) -> Arc<HyprlayerRuntime> {
        self.runtime.clone()
    }

    pub(crate) fn streams(&self) -> &StreamState {
        &self.streams
    }

    /// Runs a worktree watcher on exactly the workstreams some connection watches.
    pub(crate) async fn sync_worktree_watch(&self) -> Result<(), WireError> {
        let _serial = self.worktree_watch.lock().await;
        let wanted = self.clients.watched_worktrees();
        self.runtime.workstreams().watch(wanted).await.wire()
    }

    /// A desktop's `read_attachment` keeps its bytes raw, for the writer to base64 a part at a time.
    pub(crate) async fn answer(&self, body: Request) -> Result<Answer, WireError> {
        match body {
            Request::ReadAttachment { path } if self.agent_token().is_none() => self
                .runtime
                .attachments()
                .read(path)
                .await
                .map(|raw| Answer::Base64 {
                    envelope: Response::ReadAttachment(String::new()),
                    raw,
                    hold: None,
                })
                .wire(),
            Request::ReadSessionImage {
                session_id,
                path,
                fit,
            } if self.agent_token().is_none() => self
                .runtime
                .session_images()
                .read(session_id, path, fit)
                .await
                .map(|lookup| image_answer(lookup, Response::ReadSessionImage))
                .wire(),
            Request::ReadToolImage {
                session_id,
                tool_use_id,
                path,
                fit,
            } if self.agent_token().is_none() => self
                .runtime
                .session_images()
                .read_tool(session_id, tool_use_id, path, fit)
                .await
                .map(|lookup| image_answer(lookup, Response::ReadToolImage))
                .wire(),
            body => self.dispatch_checked(body).await.map(Answer::Response),
        }
    }

    /// The one entry point for requests: an agent connection is checked against its allowlist first.
    pub(crate) async fn dispatch_checked(&self, mut body: Request) -> Result<Response, WireError> {
        let Some(token) = self.agent_token() else {
            if let Some(target) = request_lead_target(&body) {
                self.require_peer_lead_target(target).await?;
            }
            return self.dispatch(body).await;
        };
        let control = self.runtime.agent_control();
        let identity = control.identify(&token).wire()?;
        if control.level_of(&identity).await == AgentControlLevel::Off {
            return Err(wire_error(CoreError::AgentControlOff));
        }
        let filter = agent_access::authorize(&control, &identity, &mut body)
            .await
            .wire()?;
        let response = self.dispatch(body).await?;
        match filter {
            Some(filter) => agent_access::filter(response, filter).wire(),
            None => Ok(response),
        }
    }

    pub(crate) fn is_agent(&self, conn: u64) -> bool {
        self.clients.agent_token(conn).is_some()
    }

    /// The token this request's connection announced with `announce_agent`.
    pub(crate) fn agent_token(&self) -> Option<String> {
        crate::CONN
            .try_with(|conn| self.clients.agent_token(*conn))
            .ok()
            .flatten()
    }

    /// Whose action a script this request starts is.
    fn started_by(&self) -> Result<StartedBy, WireError> {
        let identity = self
            .agent_token()
            .map(|token| self.runtime.agent_control().identify(&token))
            .transpose()
            .wire()?;
        Ok(StartedBy::caller(identity.as_ref()))
    }

    /// The agent this connection speaks for, when it announced one that still resolves.
    fn agent_caller(&self) -> Option<AgentCaller> {
        let token = self.agent_token()?;
        let identity = self.runtime.agent_control().identify(&token).ok()?;
        Some(identity.caller)
    }

    fn agent_identity(&self, command: &str) -> Result<AgentIdentity, WireError> {
        let token = self.agent_token().ok_or_else(|| {
            wire_error(CoreError::AgentControlDenied {
                detail: format!("{command} is for agent connections; call announce_agent first"),
            })
        })?;
        self.runtime.agent_control().identify(&token).wire()
    }

    /// The announced identity of the connection this request came on.
    pub(crate) fn caller(&self) -> Option<ClientRef> {
        crate::CONN
            .try_with(|conn| self.clients.client_ref(*conn))
            .ok()
            .flatten()
    }

    /// The connection a terminal call came on, as the pty's viewer.
    fn viewer(&self) -> Option<u64> {
        crate::CONN.try_with(|conn| *conn).ok()
    }

    /// `live`, seated for this connection: it counts toward the terminal's size while it streams.
    pub(crate) fn view(&self, live: RingReader) -> RingReader {
        match self.viewer() {
            Some(id) => live.view(Viewer {
                id,
                client: self.clients.client_ref(id).map(|c| c.client_id),
                follows: self.clients.terminal_size(id),
                takes: self.clients.size_owner(id),
                frames: self.clients.screen_frames(id),
                theme: self.clients.terminal_theme(id),
            }),
            None => live,
        }
    }

    pub(crate) fn renders_frames(&self) -> bool {
        self.viewer()
            .is_some_and(|conn| self.clients.screen_frames(conn))
    }

    pub(crate) fn decoder(&self) -> Decoder {
        Decoder::new(
            self.clients.clone(),
            crate::CONN.try_with(|conn| *conn).ok(),
        )
    }

    fn peer_supports_harness(&self, harness: Harness) -> bool {
        self.viewer()
            .is_none_or(|conn| self.clients.supports_harness(conn, harness))
    }

    fn peer_supports_lead_harness(&self, harness: Harness) -> bool {
        self.viewer()
            .is_none_or(|conn| self.clients.supports_lead_harness(conn, harness))
    }

    fn peer_supports_all_lead_harnesses(&self) -> bool {
        Harness::lead_harnesses().all(|h| self.peer_supports_lead_harness(h))
    }

    fn check_peer_lead_harness(&self, harness: Harness) -> Result<(), WireError> {
        if self.peer_supports_lead_harness(harness) {
            return Ok(());
        }
        Err(WireError {
            code: "lead_harness_unsupported".into(),
            message: format!(
                "This project's Lead runs on {}. Update Hyprlayer on this device to talk to it.",
                harness.display_name()
            ),
            remedy: None,
            stale_transcript: None,
        })
    }

    async fn lead_settings(&self) -> hyprlayer_core::settings::LeadSettings {
        self.runtime.settings().get().await.agent_control.lead()
    }

    pub(crate) async fn require_peer_lead_target(
        &self,
        target: LeadTarget<'_>,
    ) -> Result<(), WireError> {
        if self.agent_token().is_some() || self.peer_supports_all_lead_harnesses() {
            return Ok(());
        }
        match target {
            LeadTarget::Project(project_path) => {
                let lead = self.lead_settings().await;
                self.check_peer_lead_harness(lead.harness(project_path))
            }
            LeadTarget::Sitting(project_path) => {
                if let Ok(leads) = self.runtime.agent_control().list_leads().await
                    && let Some(sitting) = leads
                        .into_iter()
                        .find(|l| l.project_path == project_path)
                        .and_then(|l| l.session_harness)
                {
                    self.check_peer_lead_harness(sitting)?;
                }
                Ok(())
            }
            LeadTarget::Handoff(session_id) => {
                let Some(row) = self.lead_session(session_id).await else {
                    return Ok(());
                };
                self.check_peer_lead_harness(row.harness)?;
                let Ok(ws) = self.runtime.workstreams().find(&row.workstream_id).await else {
                    return Ok(());
                };
                if !ws.lead {
                    return Ok(());
                }
                let lead = self.lead_settings().await;
                if lead.enabled {
                    self.check_peer_lead_harness(lead.harness(&ws.project_path))?;
                }
                Ok(())
            }
            LeadTarget::Session(session_id) => match self.lead_session(session_id).await {
                Some(row) => self.check_peer_lead_harness(row.harness),
                None => Ok(()),
            },
        }
    }

    async fn lead_session(&self, session_id: &str) -> Option<Session> {
        self.runtime
            .sessions()
            .get(session_id)
            .await
            .ok()
            .flatten()
            .filter(|row| row.lead)
    }

    fn compat_lead_view(&self, mut view: LeadView) -> LeadView {
        if !self.peer_supports_harness(view.harness) {
            view.harness = Harness::default();
        }
        if view
            .session_harness
            .is_some_and(|h| !self.peer_supports_harness(h))
        {
            view.session_harness = None;
            view.session_id = None;
        }
        view
    }

    fn compat_setup_status(&self, mut status: SetupStatus) -> SetupStatus {
        status
            .agents
            .retain(|agent| self.peer_supports_harness(agent.harness));
        if status
            .lead
            .harness
            .is_some_and(|h| !self.peer_supports_harness(h))
        {
            status.lead.harness = None;
            status.lead.needs = None;
        }
        status
    }

    fn compat_binaries(&self, mut binaries: Vec<BinaryStatus>) -> Vec<BinaryStatus> {
        binaries.retain(|b| {
            Harness::ALL
                .into_iter()
                .find(|h| hyprlayer_core::agent::binary_kind(*h) == b.kind)
                .is_none_or(|h| self.peer_supports_harness(h))
        });
        binaries
    }

    fn compat_bootstrap(&self, mut result: BootstrapResult) -> BootstrapResult {
        result.binaries = self.compat_binaries(result.binaries);
        result
    }

    fn compat_sessions(&self, mut sessions: Vec<Session>) -> Vec<Session> {
        sessions.retain(|s| self.peer_supports_harness(s.harness));
        sessions
    }

    fn compat_active_sessions(&self, mut sessions: Vec<ActiveSession>) -> Vec<ActiveSession> {
        sessions.retain(|a| self.peer_supports_harness(a.session.harness));
        sessions
    }

    fn compat_doc_meta(&self, mut meta: DocMeta) -> DocMeta {
        if meta
            .agent
            .as_ref()
            .is_some_and(|a| !self.peer_supports_harness(a.harness))
        {
            meta.agent = None;
        }
        meta
    }

    fn compat_query_result(&self, mut result: QueryResult) -> QueryResult {
        result.items = result
            .items
            .into_iter()
            .map(|meta| self.compat_doc_meta(meta))
            .collect();
        result
    }

    fn compat_document(&self, mut doc: Document) -> Document {
        doc.meta = self.compat_doc_meta(doc.meta);
        doc
    }
}

fn connection(command: &str) -> Result<u64, WireError> {
    crate::CONN
        .try_with(|conn| *conn)
        .map_err(|_| WireError::protocol(format!("{command} needs a client connection")))
}

pub fn wire_error(e: CoreError) -> WireError {
    // The message stays one sentence; the git or HTTP detail goes to the log.
    match &e {
        CoreError::SkillFetchFailed { detail } => tracing::warn!("skill fetch failed: {detail}"),
        CoreError::SkillSourceRefused { detail, .. } => {
            tracing::warn!("skill source refused: {detail}")
        }
        CoreError::AccountSignInFailed { detail } => {
            tracing::warn!("Cloud sign-in failed: {detail}")
        }
        CoreError::AccountUnreachable { detail } => {
            tracing::warn!("Hyprlayer Cloud unreachable: {detail}")
        }
        _ => {}
    }
    WireError {
        code: e.code().to_string(),
        message: e.message(),
        remedy: e.remedy(),
        stale_transcript: match &e {
            CoreError::StaleTranscript {
                rev,
                committed_rev,
                missing_turns,
                ..
            } => Some(StaleTranscript {
                rev: *rev,
                committed_rev: *committed_rev,
                missing_turns: *missing_turns,
            }),
            _ => None,
        },
    }
}

pub(crate) trait Wire<T> {
    fn wire(self) -> Result<T, WireError>;
}

impl<T> Wire<T> for Result<T, CoreError> {
    fn wire(self) -> Result<T, WireError> {
        self.map_err(wire_error)
    }
}

async fn blocking<T, F>(label: &str, f: F) -> Result<T, WireError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    tokio::task::spawn_blocking(f).await.map_err(|e| {
        tracing::error!("{label} task failed: {e}");
        WireError::internal(format!("{label} task: {e}"))
    })
}

const WORKTREE_GONE: &str = "The worktree may have been deleted; archive this workstream.";
const COMMIT_GONE: &str = "This commit may no longer be on the branch after a rebase or squash-merge; \
     reopen the file from the Commits tab.";

/// Base64 decoded over itself, a quad-aligned chunk at a time: decoding never outgrows its input.
fn decode_in_place(mut buf: Vec<u8>) -> Result<Vec<u8>, base64::DecodeSliceError> {
    const CHUNK: usize = 4096;
    let mut out = [0u8; CHUNK / 4 * 3];
    let (mut read, mut written) = (0, 0);
    while read < buf.len() {
        let end = (read + CHUNK).min(buf.len());
        let n = B64.decode_slice(&buf[read..end], &mut out)?;
        buf[written..written + n].copy_from_slice(&out[..n]);
        (read, written) = (end, written + n);
    }
    buf.truncate(written);
    Ok(buf)
}

fn file_conflict() -> WireError {
    WireError {
        code: "file_conflict".into(),
        message: "The file changed on disk since you opened it.".into(),
        remedy: Some(
            "Reload the file to pick up the external changes, then re-apply your edits.".into(),
        ),
        stale_transcript: None,
    }
}

fn item_view(item: Workstream, link: Option<LinkStatus>) -> WorkstreamView {
    let dir = Path::new(&item.worktree_path);
    let git = if item.is_folder() {
        worktree::folder_status(dir)
    } else {
        worktree::status(dir, &item.base_branch, item.merged_pr_head(), link)
    };
    WorkstreamView {
        item,
        git,
        seed: None,
        setup_refused: None,
    }
}

/// A setup run's refusal as the agent that created the workstream should hear it; any other
/// failure shows only in the setup output.
fn setup_refusal(
    ran: hyprlayer_core::Result<hyprlayer_core::runtime::scripts::LifecycleResult>,
) -> Option<ScriptRefusal> {
    match ran {
        Err(refused @ CoreError::LeadScriptUnconfined { .. }) => Some(ScriptRefusal {
            message: refused.to_string(),
            remedy: refused.remedy(),
        }),
        _ => None,
    }
}

async fn status_batch<F>(
    items: Vec<Workstream>,
    link_for: F,
) -> Result<Vec<WorkstreamView>, WireError>
where
    F: Fn(&Workstream) -> Option<LinkStatus> + Send + Sync + 'static,
{
    let link_for = Arc::new(link_for);
    let handles: Vec<_> = items
        .into_iter()
        .map(|item| {
            let link_for = link_for.clone();
            tokio::task::spawn_blocking(move || {
                let link = link_for(&item);
                item_view(item, link)
            })
        })
        .collect();
    let mut views = Vec::with_capacity(handles.len());
    for handle in handles {
        views.push(handle.await.map_err(|e| {
            tracing::error!("workstream status task failed: {e}");
            WireError::internal(format!("status task: {e}"))
        })?);
    }
    Ok(views)
}

impl Server {
    /// claude waits on its hook, and a setup script can take minutes.
    fn setup_detached(&self, workstream: Workstream, by: StartedBy) {
        let runtime = self.runtime.clone();
        // WHY: tracked as a request, so a stop ends it as it does a request's Setup; the script
        // itself still finishes (`Exec::finishes_on_stop`).
        self.running.spawn(async move {
            let id = workstream.id.clone();
            let request = RunLifecycleRequest {
                workstream,
                kind: ScriptKind::Setup,
                by,
            };
            if let Err(e) = runtime.scripts().run_lifecycle(request).await {
                tracing::warn!("setup script for workstream {id} did not run: {e}");
            }
        });
    }

    /// An archive can run `gh` and the archive script, past claude's 5 s hook timeout.
    fn archive_detached(
        &self,
        found: hyprlayer_core::Result<Option<Workstream>>,
        by: StartedBy,
    ) -> ClaudeWorktreeAnswer {
        let workstream = match found {
            Ok(Some(workstream)) => workstream,
            Ok(None) => return ClaudeWorktreeAnswer::Fallback,
            Err(e) => {
                tracing::info!("claude's worktree stays: {e}");
                return ClaudeWorktreeAnswer::Fallback;
            }
        };
        let path = workstream.worktree_path.clone();
        let runtime = self.runtime.clone();
        self.running.spawn(async move {
            let request = ArchiveWorkstreamRequest {
                id: workstream.id.clone(),
                skip_scripts: false,
            };
            if let Err(e) = runtime.workstreams().archive_by(request, by).await {
                tracing::warn!(
                    "archive of claude's workstream {} failed: {e}",
                    workstream.id
                );
            }
        });
        ClaudeWorktreeAnswer::Path(path)
    }

    async fn adopt_head_branches(&self, mut views: Vec<WorkstreamView>) -> Vec<WorkstreamView> {
        let observed = views
            .iter()
            .map(|v| HeadBranchObservation {
                item: v.item.clone(),
                head_branch: v.git.branch.clone(),
            })
            .collect();
        let adoptions = match self
            .runtime
            .workstreams()
            .adopt_head_branches(observed)
            .await
        {
            Ok(adoptions) => adoptions,
            Err(e) => {
                tracing::warn!("branch adoption write failed, retrying next sweep: {e}");
                return views;
            }
        };
        for adoption in adoptions {
            if let Some(view) = views
                .iter_mut()
                .find(|v| v.item.id == adoption.workstream_id)
            {
                view.item.branch = adoption.branch;
                view.item.pr_number = None;
                view.item.observed_pr = None;
            }
        }
        views
    }

    async fn with_worktree_base_remedy<T, F>(
        &self,
        id: &str,
        op: &'static str,
        remedy: &'static str,
        f: F,
    ) -> Result<T, WireError>
    where
        T: Send + 'static,
        F: FnOnce(&Path, &str) -> Result<T, CoreError> + Send + 'static,
    {
        let item = self.runtime.workstreams().find(id).await.wire()?;
        blocking(op, move || {
            f(Path::new(&item.worktree_path), &item.base_branch)
        })
        .await?
        .map_err(|e| {
            // The client sees `op` as the code; the log keeps the real one.
            tracing::debug!("{op} on workstream {id} failed: {}: {e}", e.code());
            WireError {
                code: op.to_string(),
                message: e.to_string(),
                remedy: Some(remedy.into()),
                stale_transcript: None,
            }
        })
    }

    async fn with_worktree_base<T, F>(
        &self,
        id: &str,
        op: &'static str,
        f: F,
    ) -> Result<T, WireError>
    where
        T: Send + 'static,
        F: FnOnce(&Path, &str) -> Result<T, CoreError> + Send + 'static,
    {
        self.with_worktree_base_remedy(id, op, WORKTREE_GONE, f)
            .await
    }

    async fn with_worktree<T, F>(&self, id: &str, op: &'static str, f: F) -> Result<T, WireError>
    where
        T: Send + 'static,
        F: FnOnce(&Path) -> Result<T, CoreError> + Send + 'static,
    {
        self.with_worktree_base(id, op, move |p: &Path, _: &str| f(p))
            .await
    }

    async fn with_worktree_remedy<T, F>(
        &self,
        id: &str,
        op: &'static str,
        remedy: &'static str,
        f: F,
    ) -> Result<T, WireError>
    where
        T: Send + 'static,
        F: FnOnce(&Path) -> Result<T, CoreError> + Send + 'static,
    {
        self.with_worktree_base_remedy(id, op, remedy, move |p: &Path, _: &str| f(p))
            .await
    }
}

impl Dispatch for Server {
    async fn get_bootstrap(&self) -> Result<BootstrapResult, WireError> {
        let result = self.runtime.projects().bootstrap().await.wire()?;
        Ok(self.compat_bootstrap(result))
    }

    async fn get_project(&self, path: String) -> Result<Option<ProjectInspection>, WireError> {
        self.runtime.projects().inspect(&path).await.wire()
    }

    async fn inspect_repo_path(&self, path: String) -> Result<RepoPathStatus, WireError> {
        Ok(self.runtime.projects().inspect_repo_path(&path))
    }

    async fn import_project(
        &self,
        path: String,
        branch: Option<String>,
        directory_name: Option<String>,
        thoughts_dir: Option<String>,
        profile: Option<String>,
        bootstrap_user: Option<String>,
    ) -> Result<ProjectView, WireError> {
        self.runtime
            .projects()
            .import_repository(ImportRepositoryRequest {
                path,
                branch,
                directory_name,
                thoughts_dir,
                profile,
                bootstrap_user,
            })
            .await
            .wire()
    }

    async fn import_local_folder(
        &self,
        path: String,
        directory_name: Option<String>,
    ) -> Result<ProjectView, WireError> {
        self.runtime
            .projects()
            .import_folder(ImportFolderRequest {
                path,
                directory_name,
            })
            .await
            .wire()
    }

    async fn clone_project(
        &self,
        url: String,
        location: Option<String>,
        name: Option<String>,
        thoughts_dir: Option<String>,
        profile: Option<String>,
        bootstrap_user: Option<String>,
    ) -> Result<ProjectView, WireError> {
        self.runtime
            .projects()
            .clone(CloneProjectRequest {
                url,
                location,
                name,
                thoughts_dir,
                profile,
                bootstrap_user,
            })
            .await
            .wire()
    }

    async fn create_project(&self, req: CreateProjectRequest) -> Result<CreatedProject, WireError> {
        let result = self.runtime.projects().create(req).await.wire()?;
        Ok(CreatedProject {
            project: result.project,
            github_url: result.github_url,
            github_error: result.github_error.map(wire_error),
        })
    }

    async fn cancel_project_add(&self) -> Result<bool, WireError> {
        Ok(self.runtime.projects().cancel_pending_adds())
    }

    async fn list_github_owners(&self) -> Result<GithubOwnersOutcome, WireError> {
        self.runtime.projects().github_owners().await.wire()
    }

    async fn publish_project_to_github(
        &self,
        op_id: String,
        path: String,
        owner: String,
        name: String,
        is_private: bool,
    ) -> Result<String, WireError> {
        self.runtime
            .projects()
            .publish(PublishProjectRequest {
                op_id,
                path,
                owner,
                name,
                is_private,
            })
            .await
            .wire()
    }

    async fn remove_project(&self, path: String, delete_files: bool) -> Result<(), WireError> {
        self.runtime
            .projects()
            .remove(&path, delete_files)
            .await
            .wire()
    }

    async fn reorder_projects(&self, paths: Vec<String>) -> Result<(), WireError> {
        self.runtime.projects().reorder(paths).await.wire()
    }

    async fn list_recent_repos(&self) -> Result<Vec<GithubRepo>, WireError> {
        self.runtime.projects().recent_repos().await.wire()
    }

    async fn list_thoughts_profiles(&self) -> Result<Vec<ThoughtsProfile>, WireError> {
        self.runtime.projects().profiles().await.wire()
    }

    async fn create_thoughts_profile(
        &self,
        name: String,
        thoughts_repo: Option<String>,
    ) -> Result<ThoughtsProfile, WireError> {
        self.runtime
            .projects()
            .create_profile(&name, thoughts_repo)
            .await
            .wire()
    }

    async fn sync_thoughts(
        &self,
        path: String,
        message: Option<String>,
    ) -> Result<SyncThoughtsResult, WireError> {
        self.runtime
            .projects()
            .sync_thoughts(SyncThoughtsRequest { path, message })
            .await
            .wire()
    }

    async fn run_backend_health(&self, path: String) -> Result<BackendHealth, WireError> {
        self.runtime.projects().backend_health(&path).await.wire()
    }

    async fn get_worktree_files(&self, path: String) -> Result<Vec<String>, WireError> {
        self.runtime.projects().worktree_files(&path).await.wire()
    }

    async fn set_worktree_files(
        &self,
        path: String,
        patterns: Vec<String>,
    ) -> Result<Vec<String>, WireError> {
        self.runtime
            .projects()
            .set_worktree_files(&path, patterns)
            .await
            .wire()
    }

    async fn check_worktree_files(&self, path: String) -> Result<SeedReport, WireError> {
        self.runtime
            .projects()
            .check_worktree_files(&path)
            .await
            .wire()
    }

    async fn browse_directory(&self, path: Option<String>) -> Result<DirListing, WireError> {
        Ok(self.runtime.projects().browse(path))
    }

    async fn find_project(&self, path: String) -> Result<Option<ProjectView>, WireError> {
        self.runtime.projects().find(&path).await.wire()
    }

    async fn project_source_of(&self, path: String) -> Result<ProjectSource, WireError> {
        Ok(self.runtime.projects().source_of(&path).await)
    }

    async fn get_repo_avatar(
        &self,
        owner: String,
        size: u32,
    ) -> Result<Option<RepoAvatar>, WireError> {
        let found = self.runtime.avatars().get(&owner, size).await.wire()?;
        Ok(found.map(|avatar| RepoAvatar {
            format: avatar.format,
            data: B64.encode(&avatar.bytes),
        }))
    }

    async fn set_project_icon(
        &self,
        path: String,
        icon: ProjectIcon,
    ) -> Result<ProjectView, WireError> {
        self.runtime.projects().set_icon(&path, icon).await.wire()
    }

    async fn upload_project_icon(
        &self,
        path: String,
        data: String,
        expected: ProjectIcon,
    ) -> Result<ProjectIcon, WireError> {
        self.runtime
            .projects()
            .upload_icon(&path, &data, expected)
            .await
            .wire()
    }

    async fn get_project_icon_image(&self, path: String) -> Result<Option<RepoAvatar>, WireError> {
        let found = self.runtime.projects().icon_image(&path).await.wire()?;
        Ok(found.map(|png| RepoAvatar {
            format: AvatarFormat::Png,
            data: B64.encode(png),
        }))
    }

    async fn get_release_notes(&self) -> Result<Vec<ReleaseNotes>, WireError> {
        Ok(self.runtime.release_notes().latest().await)
    }

    async fn query_docs(&self, query: ThoughtQuery) -> Result<QueryResult, WireError> {
        let result = self.runtime.library().query(query).await.wire()?;
        Ok(self.compat_query_result(result))
    }

    async fn count_docs(
        &self,
        project: Option<String>,
        filters: Option<ThoughtQuery>,
    ) -> Result<DocCounts, WireError> {
        self.runtime
            .library()
            .counts(project, filters.unwrap_or_default())
            .await
            .wire()
    }

    async fn mark_doc_read(&self, id: String) -> Result<(), WireError> {
        self.runtime.library().mark_read(&id).await.wire()
    }

    async fn mark_doc_unread(&self, id: String) -> Result<(), WireError> {
        self.runtime.library().mark_unread(&id).await.wire()
    }

    async fn get_doc(&self, id: String) -> Result<Document, WireError> {
        let doc = self.runtime.library().get(&id).await.wire()?;
        Ok(self.compat_document(doc))
    }

    async fn save_doc(
        &self,
        id: String,
        content: String,
        base_mtime_ms: f64,
    ) -> Result<DocMeta, WireError> {
        let meta = self
            .runtime
            .library()
            .save(&id, content, base_mtime_ms)
            .await
            .wire()?;
        Ok(self.compat_doc_meta(meta))
    }

    async fn patch_doc_frontmatter(
        &self,
        id: String,
        patch: FmPatch,
        base_mtime_ms: f64,
    ) -> Result<DocMeta, WireError> {
        let meta = self
            .runtime
            .library()
            .patch_frontmatter(&id, patch, base_mtime_ms)
            .await
            .wire()?;
        Ok(self.compat_doc_meta(meta))
    }

    async fn save_doc_parts(
        &self,
        id: String,
        body: String,
        frontmatter: FrontmatterEdit,
        base_mtime_ms: f64,
    ) -> Result<DocMeta, WireError> {
        let meta = self
            .runtime
            .library()
            .save_parts(&id, body, frontmatter, base_mtime_ms)
            .await
            .wire()?;
        Ok(self.compat_doc_meta(meta))
    }

    async fn resolve_related_docs(
        &self,
        id: String,
        values: Vec<String>,
    ) -> Result<Vec<RelatedLink>, WireError> {
        self.runtime
            .library()
            .resolve_related(&id, values)
            .await
            .wire()
    }

    async fn create_doc(&self, input: CreateDocumentRequest) -> Result<DocMeta, WireError> {
        let meta = self.runtime.library().create(input).await.wire()?;
        Ok(self.compat_doc_meta(meta))
    }

    async fn resolve_doc_path(&self, id: String) -> Result<String, WireError> {
        self.runtime
            .library()
            .resolve_path(&id)
            .wire()
            .map(|path| path.to_string_lossy().into_owned())
    }

    async fn doc_web_url(&self, id: String) -> Result<Option<String>, WireError> {
        let Ok(abs) = self.runtime.library().resolve_path(&id) else {
            return Ok(None);
        };
        Ok(
            tokio::task::spawn_blocking(move || gitops::file_web_url(&abs))
                .await
                .ok()
                .flatten(),
        )
    }

    async fn get_thoughts_git_status(
        &self,
        project_path: String,
    ) -> Result<ThoughtsRepoStatus, WireError> {
        self.runtime
            .library()
            .thoughts_git_status(&project_path)
            .await
            .wire()
    }

    async fn list_workstreams(
        &self,
        project_path: String,
        include_archived: bool,
    ) -> Result<Vec<WorkstreamView>, WireError> {
        let items = self
            .runtime
            .workstreams()
            .list(ListWorkstreamsRequest {
                project_path,
                include_archived,
            })
            .await
            .wire()?;
        // As in `list_all_workstreams`: with no hyprlayer config yet, the
        // workstreams still list, just without a thoughts-link status.
        let effective = match items.first() {
            Some(first) => match self
                .runtime
                .settings()
                .effective_config_for(&first.project_path)
                .await
            {
                Ok(eff) => Some(eff),
                Err(e) => {
                    tracing::warn!("no thoughts-link status for {}: {e}", first.project_path);
                    None
                }
            },
            None => None,
        };
        let home = self.runtime.home_dir().to_path_buf();
        let views = status_batch(items, move |item| {
            effective.as_ref().map(|eff| {
                thoughts_links::check_thoughts(Path::new(&item.worktree_path), eff, &home)
            })
        })
        .await?;
        Ok(self.adopt_head_branches(views).await)
    }

    async fn list_all_workstreams(&self) -> Result<Vec<WorkstreamView>, WireError> {
        let items = self.runtime.workstreams().list_all().await.wire()?;
        let mut effective = std::collections::HashMap::new();
        for path in items
            .iter()
            .map(|item| item.project_path.clone())
            .collect::<std::collections::BTreeSet<_>>()
        {
            match self.runtime.settings().effective_config_for(&path).await {
                Ok(eff) => {
                    effective.insert(path, eff);
                }
                Err(e) => tracing::warn!("no thoughts-link status for {path}: {e}"),
            }
        }
        let home = self.runtime.home_dir().to_path_buf();
        let views = status_batch(items, move |item| {
            effective.get(&item.project_path).map(|eff| {
                thoughts_links::check_thoughts(Path::new(&item.worktree_path), eff, &home)
            })
        })
        .await?;
        Ok(self.adopt_head_branches(views).await)
    }

    async fn list_workstream_bases(
        &self,
        project_path: String,
    ) -> Result<WorkstreamBases, WireError> {
        self.runtime
            .workstreams()
            .list_bases(&project_path)
            .await
            .wire()
    }

    async fn fetch_project_remote(&self, project_path: String) -> Result<(), WireError> {
        self.runtime
            .workstreams()
            .fetch_project_remote(&project_path)
            .await
            .wire()
    }

    async fn discard_project_changes(&self, project_path: String) -> Result<u32, WireError> {
        if !self
            .runtime
            .projects()
            .source_of(&project_path)
            .await
            .is_git()
        {
            return Err(WireError {
                code: "invalid_mode".into(),
                message: "This project is a plain folder, so it has no git changes to discard."
                    .into(),
                remedy: None,
                stale_transcript: None,
            });
        }
        blocking("discard_project_changes", move || {
            gitops::discard_tracked_changes(Path::new(&project_path))
        })
        .await?
        .wire()
    }

    async fn create_workstream(
        &self,
        project_path: String,
        title: String,
        base: Option<String>,
        mode: WorktreeMode,
        branch: Option<String>,
        branch_prefix: Option<String>,
    ) -> Result<WorkstreamView, WireError> {
        let runs_setup = !matches!(mode, WorktreeMode::Inplace | WorktreeMode::Attached);
        let identity = self
            .agent_token()
            .map(|token| self.runtime.agent_control().identify(&token))
            .transpose()
            .wire()?;
        let parent_workstream_id = identity
            .as_ref()
            .map(|identity| identity.workstream_id.clone());
        let result = self
            .runtime
            .agent_control()
            .create_workstream(
                identity.as_ref(),
                CreateWorkstreamRequest {
                    project_path,
                    title,
                    base,
                    mode,
                    branch,
                    branch_prefix,
                    parent_workstream_id,
                    lead: false,
                },
            )
            .await
            .wire()?;
        // TODO: Gate setup scripts on repository trust.
        let setup_refused = match runs_setup {
            true => {
                let ran = self
                    .runtime
                    .scripts()
                    .run_lifecycle(RunLifecycleRequest {
                        workstream: result.item.clone(),
                        kind: ScriptKind::Setup,
                        by: StartedBy::caller(identity.as_ref()),
                    })
                    .await;
                if let Err(e) = &ran {
                    tracing::warn!(
                        "setup script for workstream {} did not run: {e}",
                        result.item.id
                    );
                }
                setup_refusal(ran)
            }
            false => None,
        };

        let seed = result.seed;
        let mut view = blocking("create_workstream_status", move || {
            item_view(result.item, result.link)
        })
        .await?;
        view.seed = seed;
        view.setup_refused = setup_refused;
        Ok(view)
    }

    async fn get_branch_prefixes(
        &self,
        project_path: String,
    ) -> Result<ResolvedBranchPrefixes, WireError> {
        let git = self.runtime.settings().get().await.git;
        let repo_dir = PathBuf::from(&project_path);
        let settings = blocking("read_branch_prefixes", move || {
            repo_settings::read(&repo_dir)
        })
        .await?
        .wire()?;
        let repo = settings.branches.prefixes;
        let global = git.prefixes.as_deref();
        let prefixes = branch_prefix::resolve_prefixes(global, &repo)
            .into_iter()
            .map(BranchPrefix::with_effective_keywords)
            .collect();
        Ok(ResolvedBranchPrefixes {
            prefixes,
            default_prefix: git.effective_branch_prefix(),
            source: branch_prefix::prefix_source(global, &repo),
            repo,
        })
    }

    async fn set_branch_prefixes(
        &self,
        project_path: String,
        prefixes: Vec<BranchPrefix>,
    ) -> Result<Vec<BranchPrefix>, WireError> {
        let cleaned = branch_prefix::normalize_prefixes(prefixes);
        branch_prefix::validate_prefixes(&cleaned).wire()?;
        let repo = PathBuf::from(&project_path);
        let saved = cleaned.clone();
        blocking("write_branch_prefixes", move || {
            repo_settings::set_branch_prefixes(&repo, &cleaned)
        })
        .await?
        .wire()?;
        Ok(saved)
    }

    async fn rename_workstream(&self, id: String, title: String) -> Result<(), WireError> {
        self.runtime
            .workstreams()
            .rename(RenameWorkstreamRequest { id, title })
            .await
            .wire()?;
        Ok(())
    }

    async fn preview_branch_rename(
        &self,
        id: String,
        title: String,
    ) -> Result<Option<BranchRename>, WireError> {
        self.runtime
            .workstreams()
            .preview_branch_rename(&id, &title)
            .await
            .wire()
    }

    async fn rename_workstream_branch(&self, id: String, title: String) -> Result<(), WireError> {
        self.runtime
            .workstreams()
            .rename_branch(&id, &title)
            .await
            .wire()?;
        Ok(())
    }

    async fn set_workstream_base_branch(&self, id: String, base: String) -> Result<(), WireError> {
        self.runtime
            .workstreams()
            .set_base_branch(&id, &base)
            .await
            .wire()
    }

    async fn update_workstream_from_base(&self, id: String) -> Result<PullOutcome, WireError> {
        self.runtime
            .workstreams()
            .update_from_base(&id)
            .await
            .wire()
    }

    async fn pull_workstream_branch(&self, id: String) -> Result<PullOutcome, WireError> {
        self.runtime.workstreams().pull_branch(&id).await.wire()
    }

    async fn fetch_workstream_remote(&self, id: String) -> Result<(), WireError> {
        self.runtime.workstreams().fetch_remote(&id).await.wire()
    }

    async fn set_workstream_stage(&self, id: String, stage: Stage) -> Result<(), WireError> {
        self.runtime
            .workstreams()
            .update(UpdateWorkstreamRequest {
                id,
                stage: Some(stage),
            })
            .await
            .wire()?;
        Ok(())
    }

    async fn attach_workstream_doc(
        &self,
        id: String,
        doc_path: String,
        role: String,
    ) -> Result<Vec<WorkstreamDoc>, WireError> {
        self.runtime
            .workstreams()
            .attach_doc(&id, &doc_path, &role)
            .await
            .wire()
    }

    async fn list_workstream_docs(&self, id: String) -> Result<Vec<WorkstreamDoc>, WireError> {
        self.runtime
            .workstreams()
            .documents(WorkstreamDocumentsRequest { id })
            .await
            .wire()
    }

    async fn list_project_memory(&self, id: String) -> Result<ProjectMemory, WireError> {
        self.runtime.workstreams().project_memory(&id).await.wire()
    }

    async fn save_project_memory_file(
        &self,
        id: String,
        name: String,
        content: String,
        base_mtime_ms: f64,
    ) -> Result<(), WireError> {
        self.runtime
            .workstreams()
            .save_project_memory_file(&id, &name, content, base_mtime_ms)
            .await
            .wire()
    }

    async fn archive_workstream(&self, id: String, skip_scripts: bool) -> Result<(), WireError> {
        self.runtime
            .workstreams()
            .archive(ArchiveWorkstreamRequest { id, skip_scripts })
            .await
            .wire()?;
        Ok(())
    }

    async fn list_child_workstreams(&self, id: String) -> Result<Vec<ChildWorkstream>, WireError> {
        self.runtime.workstreams().active_children(&id).await.wire()
    }

    async fn list_archived_workstreams(&self) -> Result<Vec<ArchivedWorkstreamView>, WireError> {
        let items = self
            .runtime
            .workstreams()
            .list_archived_details()
            .await
            .wire()?;
        Ok(items
            .into_iter()
            .map(|a| ArchivedWorkstreamView {
                item: a.item,
                archive_path: a.archive_path,
                archive_exists: a.archive_exists,
                info: a.info,
            })
            .collect())
    }

    async fn restore_workstream(
        &self,
        id: String,
        target: Option<String>,
    ) -> Result<WorkstreamView, WireError> {
        let result = self
            .runtime
            .workstreams()
            .restore(RestoreWorkstreamRequest {
                id,
                target: target.map(PathBuf::from),
            })
            .await
            .wire()?;
        blocking("restore_workstream_status", move || {
            item_view(result.item, result.link)
        })
        .await
    }

    async fn delete_archived_workstream(&self, id: String) -> Result<(), WireError> {
        self.runtime
            .workstreams()
            .purge(PurgeWorkstreamRequest { id })
            .await
            .wire()
    }

    async fn refresh_archived_workstreams(&self) -> Result<u32, WireError> {
        self.runtime.workstreams().refresh_archived().await.wire()
    }

    async fn keep_archived_workstream(&self, id: String) -> Result<(), WireError> {
        self.runtime.workstreams().keep_archived(&id).await.wire()
    }

    async fn purge_archived_workstreams(
        &self,
        ids: Vec<String>,
    ) -> Result<ArchiveCleanupReport, WireError> {
        self.runtime.workstreams().purge_archived(ids).await.wire()
    }

    async fn reprovision_workstream(&self, id: String) -> Result<WorkstreamView, WireError> {
        let result = self
            .runtime
            .workstreams()
            .reprovision(ReprovisionWorkstreamRequest { id })
            .await
            .wire()?;
        blocking("reprovision_workstream_status", move || {
            item_view(result.item, Some(result.link))
        })
        .await
    }

    async fn worktree_git_status(&self, id: String) -> Result<WorktreeGitStatus, WireError> {
        self.with_worktree(&id, "worktree_git_status", |p| {
            gitops::worktree_git_status(p)
        })
        .await
    }

    async fn workstream_prompt_context(&self, id: String) -> Result<PromptContext, WireError> {
        let item = self.runtime.workstreams().find(&id).await.wire()?;
        let branch = item.branch.clone();
        let base_branch = item.base_branch.trim_prefix("origin/").to_string();
        let git = blocking("workstream_prompt_context", move || {
            gitops::prompt_git_vars(Path::new(&item.worktree_path), true, true, true)
        })
        .await?;
        Ok(PromptContext {
            branch,
            base_branch,
            changed_files: git.changed_files,
            diff: git.diff,
            last_commit: git.last_commit,
        })
    }

    async fn worktree_stage(&self, id: String, paths: Vec<String>) -> Result<(), WireError> {
        self.with_worktree(&id, "worktree_stage", move |p| {
            gitops::stage_files(p, &paths)
        })
        .await
    }

    async fn worktree_unstage(&self, id: String, paths: Vec<String>) -> Result<(), WireError> {
        self.with_worktree(&id, "worktree_unstage", move |p| {
            gitops::unstage_files(p, &paths)
        })
        .await
    }

    async fn worktree_discard(&self, id: String, paths: Vec<String>) -> Result<(), WireError> {
        self.with_worktree(&id, "worktree_discard", move |p| {
            gitops::discard_files(p, &paths)
        })
        .await
    }

    async fn worktree_file_sides(
        &self,
        id: String,
        path: String,
        staged: bool,
    ) -> Result<FileSides, WireError> {
        self.with_worktree(&id, "worktree_file_sides", move |p| {
            gitops::worktree_file_sides(p, &path, staged)
        })
        .await
    }

    async fn review_changed_files(
        &self,
        workstream_id: String,
    ) -> Result<ReviewFileList, WireError> {
        self.with_worktree_base(&workstream_id, "review_changed_files", |p, base| {
            review::diff::review_changed_files(p, base)
        })
        .await
    }

    async fn review_file_sides(
        &self,
        workstream_id: String,
        path: String,
    ) -> Result<ReviewFileSides, WireError> {
        self.with_worktree_base(&workstream_id, "review_file_sides", move |p, base| {
            review::diff::review_file_sides(p, base, &path)
        })
        .await
    }

    async fn get_review(&self, workstream_id: String) -> Result<ReviewView, WireError> {
        self.runtime.reviews().get(&workstream_id).await.wire()
    }

    async fn summarize_validation_report(
        &self,
        report: String,
    ) -> Result<Option<ValidationSummary>, WireError> {
        self.runtime
            .providers()
            .summarize_validation(&report)
            .await
            .wire()
    }

    async fn set_review_file_viewed(
        &self,
        req: SetReviewFileViewedRequest,
    ) -> Result<(), WireError> {
        self.runtime.reviews().set_viewed(req).await.wire()
    }

    async fn add_review_comment(
        &self,
        req: AddReviewCommentRequest,
    ) -> Result<ReviewComment, WireError> {
        self.runtime.reviews().add_comment(req).await.wire()
    }

    async fn edit_review_comment(
        &self,
        workstream_id: String,
        comment_id: String,
        body: String,
    ) -> Result<(), WireError> {
        self.runtime
            .reviews()
            .edit_comment(&workstream_id, &comment_id, &body)
            .await
            .wire()
    }

    async fn delete_review_comment(
        &self,
        workstream_id: String,
        comment_id: String,
    ) -> Result<(), WireError> {
        self.runtime
            .reviews()
            .delete_comment(&workstream_id, &comment_id)
            .await
            .wire()
    }

    async fn resolve_review_comment(
        &self,
        workstream_id: String,
        comment_id: String,
        resolved: bool,
    ) -> Result<(), WireError> {
        self.runtime
            .reviews()
            .resolve_comment(&workstream_id, &comment_id, resolved)
            .await
            .wire()
    }

    async fn resolve_review_note(
        &self,
        workstream_id: String,
        note_id: String,
        resolved: bool,
    ) -> Result<(), WireError> {
        self.runtime
            .reviews()
            .resolve_note(&workstream_id, &note_id, resolved)
            .await
            .wire()
    }

    async fn submit_review(
        &self,
        req: SubmitReviewRequest,
    ) -> Result<SubmitReviewResult, WireError> {
        self.runtime.reviews().submit(req).await.wire()
    }

    async fn mark_review_round_delivered(
        &self,
        workstream_id: String,
        round: u32,
    ) -> Result<(), WireError> {
        self.runtime
            .reviews()
            .mark_delivered(&workstream_id, round)
            .await
            .wire()
    }

    async fn start_goal(&self, request: StartGoalRequest) -> Result<Goal, WireError> {
        // An agent's goal runs the spawn checks and records the agent as the new session's parent.
        if self.agent_token().is_some() {
            let identity = self.agent_identity("start_goal")?;
            return self
                .runtime
                .agent_control()
                .start_goal(&identity, request)
                .await
                .wire();
        }
        self.runtime
            .goals()
            .start(request, self.caller())
            .await
            .wire()
    }

    async fn pause_goal(&self, goal_id: String) -> Result<Goal, WireError> {
        self.runtime.goals().pause(&goal_id).await.wire()
    }

    async fn resume_goal(&self, goal_id: String) -> Result<Goal, WireError> {
        self.runtime.goals().resume(&goal_id).await.wire()
    }

    async fn stop_goal(&self, goal_id: String) -> Result<Goal, WireError> {
        self.runtime.goals().stop(&goal_id).await.wire()
    }

    async fn update_goal(&self, goal_id: String, patch: GoalPatch) -> Result<Goal, WireError> {
        self.runtime.goals().update(&goal_id, patch).await.wire()
    }

    async fn get_goal(&self, goal_id: String) -> Result<GoalDetail, WireError> {
        self.runtime.goals().get(&goal_id).await.wire()
    }

    async fn list_goals(
        &self,
        workstream_id: Option<String>,
        active_only: bool,
    ) -> Result<Vec<Goal>, WireError> {
        self.runtime
            .goals()
            .list(workstream_id.as_deref(), active_only)
            .await
            .wire()
    }

    async fn derive_goal(&self, request: DeriveGoalRequest) -> Result<GoalSpec, WireError> {
        self.runtime.goals().derive(request).await.wire()
    }

    async fn worktree_list_dir(
        &self,
        id: String,
        path: String,
    ) -> Result<Vec<DirEntry>, WireError> {
        self.with_worktree(&id, "worktree_list_dir", move |p| {
            gitops::list_dir(p, &path)
        })
        .await
    }

    async fn worktree_read_file(
        &self,
        id: String,
        path: String,
    ) -> Result<WorktreeFile, WireError> {
        self.with_worktree(&id, "worktree_read_file", move |p| {
            let content = gitops::read_text_file(p, &path)?;
            let mtime_ms = gitops::file_mtime_ms(p, &path)?;
            Ok(WorktreeFile { content, mtime_ms })
        })
        .await
    }

    async fn worktree_write_file(
        &self,
        id: String,
        path: String,
        content: String,
        base_mtime_ms: f64,
    ) -> Result<f64, WireError> {
        let item = self.runtime.workstreams().find(&id).await.wire()?;
        let worktree = PathBuf::from(&item.worktree_path);
        blocking("worktree_write_file", move || -> Result<f64, WireError> {
            if base_mtime_ms > 0.0
                && let Ok(current) = gitops::file_mtime_ms(&worktree, &path)
                && (current - base_mtime_ms).abs() > 0.5
            {
                return Err(file_conflict());
            }
            gitops::write_text_file(&worktree, &path, &content).wire()?;
            gitops::file_mtime_ms(&worktree, &path).wire()
        })
        .await?
    }

    async fn list_slash_commands(&self, id: String) -> Result<Vec<SlashCommand>, WireError> {
        let home = self.runtime.skills().skill_home();
        let plugin = self.runtime.agent_control().launch_plugin_dir().await;
        self.with_worktree(&id, "list_slash_commands", move |p| {
            Ok(skills::list_slash_commands(p, &home, plugin.as_deref()))
        })
        .await
    }

    async fn worktree_search_files(
        &self,
        id: String,
        query: String,
        limit: u32,
    ) -> Result<Vec<String>, WireError> {
        self.with_worktree(&id, "worktree_search_files", move |p| {
            gitops::search_files(p, &query, limit as usize)
        })
        .await
    }

    async fn list_workstream_commits(&self, id: String) -> Result<Vec<CommitEntry>, WireError> {
        self.with_worktree_base(&id, "list_workstream_commits", |p, base| {
            gitops::list_commits(p, base)
        })
        .await
    }

    async fn worktree_commit_files(
        &self,
        id: String,
        sha: String,
    ) -> Result<Vec<GitFileEntry>, WireError> {
        self.with_worktree_remedy(&id, "worktree_commit_files", COMMIT_GONE, move |p| {
            gitops::commit_files(p, &sha)
        })
        .await
    }

    async fn worktree_commit_file_sides(
        &self,
        id: String,
        sha: String,
        path: String,
    ) -> Result<FileSides, WireError> {
        self.with_worktree_remedy(&id, "worktree_commit_file_sides", COMMIT_GONE, move |p| {
            gitops::commit_file_sides(p, &sha, &path)
        })
        .await
    }

    async fn watch_worktree(&self, workstream_id: Option<String>) -> Result<(), WireError> {
        let conn = connection("watch_worktree")?;
        self.clients.watch_worktree(conn, workstream_id);
        self.sync_worktree_watch().await
    }

    async fn workstream_pr_status(&self, id: String) -> Result<PrLookup, WireError> {
        self.runtime
            .workstreams()
            .pr_status(WorkstreamPrStatusRequest { id })
            .await
            .wire()
    }

    async fn list_workstream_open_prs(
        &self,
        id: String,
        query: String,
    ) -> Result<Vec<PrSummary>, WireError> {
        self.runtime
            .workstreams()
            .list_open_prs(&id, &query)
            .await
            .wire()
    }

    async fn preview_workstream_pr(
        &self,
        id: String,
        pr_number: u32,
    ) -> Result<Option<PrSummary>, WireError> {
        self.runtime
            .workstreams()
            .preview_pr(&id, pr_number)
            .await
            .wire()
    }

    async fn attach_workstream_pr(
        &self,
        id: String,
        pr_number: u32,
    ) -> Result<Option<PrStatus>, WireError> {
        self.runtime
            .workstreams()
            .attach_pr(&id, pr_number)
            .await
            .wire()
    }

    async fn detach_workstream_pr(&self, id: String) -> Result<(), WireError> {
        self.runtime.workstreams().find(&id).await.wire()?;
        self.runtime.workstreams().detach_pr(&id).await.wire()
    }

    async fn merge_workstream_pr(&self, id: String, method: MergeMethod) -> Result<(), WireError> {
        self.runtime
            .workstreams()
            .merge_pr(&id, method)
            .await
            .wire()
    }

    async fn list_merge_lines(&self, project_path: String) -> Result<Vec<MergeLine>, WireError> {
        self.runtime.merge_lines().list(&project_path).await.wire()
    }

    async fn preview_merge_join(
        &self,
        workstream_id: String,
    ) -> Result<MergeJoinPreview, WireError> {
        self.runtime
            .merge_lines()
            .preview(&workstream_id)
            .await
            .wire()
    }

    async fn get_merge_method(&self, project_path: String) -> Result<MergeMethod, WireError> {
        self.runtime
            .merge_lines()
            .method(&project_path)
            .await
            .wire()
    }

    async fn set_merge_method(
        &self,
        project_path: String,
        method: MergeMethod,
    ) -> Result<(), WireError> {
        self.runtime
            .merge_lines()
            .set_method(&project_path, method)
            .await
            .wire()
    }

    async fn join_merge_line(
        &self,
        workstream_id: String,
        place: MergePlace,
        method: Option<MergeMethod>,
    ) -> Result<MergeLine, WireError> {
        let by = self.started_by()?;
        self.runtime
            .merge_lines()
            .join(&workstream_id, place, method, by)
            .await
            .wire()
    }

    async fn move_merge_entry(
        &self,
        workstream_id: String,
        place: MergePlace,
    ) -> Result<MergeLine, WireError> {
        self.runtime
            .merge_lines()
            .move_entry(&workstream_id, place)
            .await
            .wire()
    }

    async fn take_out_merge_entry(&self, workstream_id: String) -> Result<MergeLine, WireError> {
        self.runtime
            .merge_lines()
            .take_out(&workstream_id)
            .await
            .wire()
    }

    async fn approve_merge_group(
        &self,
        project_path: String,
        target: String,
        approval: MergeApproval,
    ) -> Result<MergeLine, WireError> {
        self.runtime
            .merge_lines()
            .approve(&project_path, &target, approval)
            .await
            .wire()
    }

    async fn resume_merge_line(
        &self,
        project_path: String,
        target: String,
        approval: Option<MergeApproval>,
    ) -> Result<MergeLine, WireError> {
        self.runtime
            .merge_lines()
            .resume(&project_path, &target, approval)
            .await
            .wire()
    }

    async fn resume_merge_line_for_lead(
        &self,
        project_path: String,
        target: String,
    ) -> Result<MergeLine, WireError> {
        let lead = self.agent_identity("resume_merge_line_for_lead")?;
        self.runtime
            .merge_lines()
            .resume_for_lead(&project_path, &target, &lead)
            .await
            .wire()
    }

    async fn send_user_message(
        &self,
        session_id: String,
        text: String,
        attached_docs: Vec<String>,
        prompt_name: Option<String>,
        client_message_id: Option<String>,
        base_rev: Option<u64>,
    ) -> Result<(), WireError> {
        let context = SendContext {
            base_rev,
            author: self.caller(),
            ..SendContext::default()
        };
        if self.agent_token().is_none() {
            self.runtime.agent_control().note_human_turn(&session_id);
        }
        self.runtime
            .sessions()
            .send(
                &session_id,
                &text,
                &attached_docs,
                prompt_name.as_deref(),
                client_message_id.as_deref(),
                context,
            )
            .await
            .wire()
    }

    async fn send_chat_message(
        &self,
        session_id: String,
        text: String,
        attached_docs: Vec<String>,
        prompt_name: Option<String>,
        client_message_id: Option<String>,
        base_rev: Option<u64>,
    ) -> Result<Option<String>, WireError> {
        self.runtime
            .agent_control()
            .send_session_message(
                &session_id,
                &text,
                &attached_docs,
                prompt_name.as_deref(),
                client_message_id.as_deref(),
                SendContext {
                    base_rev,
                    author: self.caller(),
                    ..SendContext::default()
                },
            )
            .await
            .wire()
    }

    async fn send_message_now(
        &self,
        session_id: String,
        text: String,
        attached_docs: Vec<String>,
        prompt_name: Option<String>,
        client_message_id: Option<String>,
        base_rev: Option<u64>,
    ) -> Result<Option<String>, WireError> {
        self.runtime
            .agent_control()
            .send_session_message(
                &session_id,
                &text,
                &attached_docs,
                prompt_name.as_deref(),
                client_message_id.as_deref(),
                SendContext {
                    base_rev,
                    author: self.caller(),
                    now: true,
                    ..SendContext::default()
                },
            )
            .await
            .wire()
    }

    async fn send_queued_now(&self, session_id: String) -> Result<(), WireError> {
        self.runtime
            .sessions()
            .send_queued_now(&session_id)
            .await
            .wire()
    }

    async fn respond_permission(
        &self,
        session_id: String,
        request_id: String,
        allow: bool,
        message: Option<String>,
    ) -> Result<(), WireError> {
        self.runtime
            .sessions()
            .respond_permission(&session_id, &request_id, allow, message.as_deref())
            .await
            .wire()
    }

    async fn answer_question(
        &self,
        session_id: String,
        request_id: String,
        answers: QuestionAnswers,
    ) -> Result<(), WireError> {
        match self.agent_token() {
            // An agent answers only a question still pending, in its own name.
            Some(_) => {
                let identity = self.agent_identity("answer_question")?;
                self.runtime
                    .agent_control()
                    .answer_session_question(&identity, &session_id, &request_id, answers)
                    .await
            }
            None => {
                self.runtime
                    .sessions()
                    .answer(&session_id, &request_id, answers)
                    .await
            }
        }
        .wire()
    }

    async fn interrupt_session(&self, session_id: String) -> Result<(), WireError> {
        match self.agent_caller() {
            Some(caller) => {
                self.runtime
                    .agent_control()
                    .cut(&caller, &session_id, Cut::Interrupt)
                    .await
            }
            None => self.runtime.sessions().interrupt(&session_id).await,
        }
        .wire()
    }

    async fn cancel_queued_message(
        &self,
        session_id: String,
        client_message_id: String,
    ) -> Result<bool, WireError> {
        self.runtime
            .sessions()
            .cancel_queued_message(&session_id, &client_message_id)
            .await
            .wire()
    }

    async fn kill_session(&self, session_id: String) -> Result<(), WireError> {
        let sessions = self.runtime.sessions();
        match (self.agent_token(), self.agent_caller()) {
            (Some(_), Some(caller)) => {
                self.runtime
                    .agent_control()
                    .cut(&caller, &session_id, Cut::Kill)
                    .await
            }
            (Some(_), None) => sessions.kill(&session_id).await,
            (None, _) => sessions.stop_by_person(&session_id).await,
        }
        .wire()
    }

    async fn withdraw_session_relays(&self, session_id: String) -> Result<(), WireError> {
        self.runtime
            .agent_control()
            .withdraw_relays(&session_id)
            .await;
        Ok(())
    }

    /// Stop's escalation ends a turn, not the agent, so it leaves no person-stop mark.
    async fn force_stop_session(&self, session_id: String) -> Result<(), WireError> {
        self.runtime.sessions().kill(&session_id).await.wire()
    }

    async fn set_session_model(
        &self,
        session_id: String,
        model: Option<String>,
    ) -> Result<(), WireError> {
        self.runtime
            .sessions()
            .set_model(&session_id, model)
            .await
            .wire()
    }

    async fn set_session_effort(
        &self,
        session_id: String,
        effort: Option<String>,
    ) -> Result<(), WireError> {
        self.runtime
            .sessions()
            .set_effort(&session_id, effort)
            .await
            .wire()
    }

    async fn set_session_harness(
        &self,
        session_id: String,
        harness: Harness,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<(), WireError> {
        self.runtime
            .sessions()
            .set_harness(&session_id, harness, model, effort)
            .await
            .wire()
    }

    async fn set_session_permission_mode(
        &self,
        session_id: String,
        mode: Option<PermissionMode>,
    ) -> Result<(), WireError> {
        self.runtime
            .sessions()
            .set_permission_mode(&session_id, mode)
            .await
            .wire()
    }

    async fn list_sessions(&self, workstream_id: String) -> Result<Vec<Session>, WireError> {
        let sessions = self.runtime.sessions().list(&workstream_id).await.wire()?;
        Ok(self.compat_sessions(sessions))
    }

    async fn get_session_log(&self, session_id: String) -> Result<Vec<SessionLogEntry>, WireError> {
        let mut log = self.runtime.sessions().log(&session_id).await.wire()?;
        let decoder = self.decoder();
        log.retain(|e| !decoder.withholds(&e.kind));
        Ok(log)
    }

    async fn list_session_turns(
        &self,
        session_id: String,
        cursor: LogCursor,
        limit: u32,
    ) -> Result<SessionTurns, WireError> {
        let caller = self.caller().map(|c| c.client_id);
        let mut turns = self
            .runtime
            .sessions()
            .list_turns(&session_id, cursor, limit, caller.as_deref())
            .await
            .wire()?;
        // The cursors name raw rows, so a page read past a withheld one still advances.
        let decoder = self.decoder();
        turns.entries.retain(|e| !decoder.withholds(&e.kind));
        Ok(turns)
    }

    async fn get_session_context(
        &self,
        session_id: String,
    ) -> Result<Option<SessionContext>, WireError> {
        self.runtime.sessions().context(&session_id).await.wire()
    }

    async fn get_session_context_breakdown(
        &self,
        session_id: String,
    ) -> Result<Option<ContextBreakdown>, WireError> {
        self.runtime
            .sessions()
            .context_breakdown(&session_id)
            .await
            .wire()
    }

    async fn refresh_session_context(&self, session_id: String) -> Result<(), WireError> {
        self.runtime.sessions().refresh_context(&session_id).await;
        Ok(())
    }

    async fn announce_client(
        &self,
        client_id: String,
        device: String,
        capabilities: Vec<String>,
    ) -> Result<AnnouncedClient, WireError> {
        let conn = connection("announce_client")?;
        let changed = self
            .clients
            .announce(conn, ClientRef { client_id, device }, capabilities);
        self.clients.send_viewers(&changed);
        Ok(AnnouncedClient {
            features: vec![TRANSCRIPT_SYNC.into()],
        })
    }

    async fn watch_sessions(
        &self,
        sessions: Vec<WatchedSession>,
    ) -> Result<Vec<SessionRev>, WireError> {
        let conn = connection("watch_sessions")?;
        let ids: Vec<String> = sessions.into_iter().map(|s| s.session_id).collect();
        let changed = self.clients.watch(conn, ids.iter().cloned().collect());
        self.clients.send_viewers(&changed);
        let caller = self.caller().map(|c| c.client_id);
        let mut revs = self
            .runtime
            .sessions()
            .revs(&ids, caller.as_deref())
            .await
            .wire()?;
        // A dropped SessionViewers is recovered here, on the next poll.
        for rev in &mut revs {
            rev.viewers = self.clients.viewers(&rev.session_id);
        }
        Ok(revs)
    }

    async fn list_active_sessions(&self) -> Result<Vec<ActiveSession>, WireError> {
        let sessions = self.runtime.sessions().list_active().await.wire()?;
        Ok(self.compat_active_sessions(sessions))
    }

    async fn set_session_title(
        &self,
        session_id: String,
        title: Option<String>,
    ) -> Result<(), WireError> {
        self.runtime
            .sessions()
            .set_title(&session_id, title)
            .await
            .wire()
    }

    async fn recap_session(&self, session_id: String) -> Result<Option<String>, WireError> {
        self.runtime.sessions().recap(&session_id).await.wire()
    }

    async fn set_session_archived(
        &self,
        session_id: String,
        archived: bool,
    ) -> Result<(), WireError> {
        self.runtime
            .sessions()
            .set_archived(&session_id, archived)
            .await
            .wire()
    }

    async fn delete_session(&self, session_id: String) -> Result<(), WireError> {
        self.runtime.sessions().delete(&session_id).await.wire()
    }

    async fn import_attachment(
        &self,
        workstream_id: String,
        src_path: String,
    ) -> Result<String, WireError> {
        self.runtime
            .attachments()
            .import(ImportAttachmentRequest {
                workstream_id,
                src_path,
            })
            .await
            .map(|path| path.to_string_lossy().into_owned())
            .wire()
    }

    async fn save_attachment(
        &self,
        workstream_id: String,
        file_name: String,
        data: String,
    ) -> Result<String, WireError> {
        let data = decode_in_place(data.into_bytes())
            .map_err(|e| WireError::protocol(format!("save_attachment data is not base64: {e}")))?;
        self.runtime
            .attachments()
            .save(SaveAttachmentRequest {
                workstream_id,
                file_name,
                data,
            })
            .await
            .map(|path| path.to_string_lossy().into_owned())
            .wire()
    }

    async fn read_attachment(&self, path: String) -> Result<String, WireError> {
        let bytes = self.runtime.attachments().read(path).await.wire()?;
        Ok(B64.encode(bytes))
    }

    async fn read_session_image(
        &self,
        session_id: String,
        path: String,
        fit: Option<ImageFit>,
    ) -> Result<SessionImage, WireError> {
        self.runtime
            .session_images()
            .read(session_id, path, fit)
            .await
            .map(inline_image)
            .wire()
    }

    async fn read_tool_image(
        &self,
        session_id: String,
        tool_use_id: String,
        path: Option<String>,
        fit: Option<ImageFit>,
    ) -> Result<SessionImage, WireError> {
        self.runtime
            .session_images()
            .read_tool(session_id, tool_use_id, path, fit)
            .await
            .map(inline_image)
            .wire()
    }

    async fn set_binary_override(
        &self,
        kind: BinaryKind,
        path: Option<String>,
    ) -> Result<Vec<BinaryStatus>, WireError> {
        let binaries = self
            .runtime
            .settings()
            .set_binary_override(kind, path)
            .await
            .wire()?;
        Ok(self.compat_binaries(binaries))
    }

    async fn redetect_binaries(&self) -> Result<Vec<BinaryStatus>, WireError> {
        Ok(self.compat_binaries(self.runtime.settings().redetect_binaries().await))
    }

    async fn detect_cli_install_methods(&self) -> Result<Vec<CliInstallMethod>, WireError> {
        Ok(self.runtime.settings().detect_cli_install_methods().await)
    }

    async fn hyprlayer_cli_update_check(&self) -> Result<CliUpdateCheck, WireError> {
        self.runtime
            .settings()
            .hyprlayer_cli_update_check()
            .await
            .wire()
    }

    async fn update_hyprlayer_cli(&self) -> Result<CliUpdateResult, WireError> {
        self.runtime.settings().update_hyprlayer_cli().await.wire()
    }

    async fn auto_update_hyprlayer_cli(
        &self,
        app_version: String,
    ) -> Result<CliAutoUpdateOutcome, WireError> {
        Ok(self
            .runtime
            .settings()
            .auto_update_hyprlayer_cli(app_version)
            .await)
    }

    async fn install_hyprlayer_cli(&self, method: CliInstallMethodId) -> Result<(), WireError> {
        self.runtime
            .settings()
            .install_hyprlayer_cli(method)
            .await
            .wire()
    }

    async fn detect_tool_install_methods(&self) -> Result<Vec<ToolInstallMethods>, WireError> {
        Ok(self.runtime.settings().detect_tool_install_methods().await)
    }

    async fn install_tool(
        &self,
        kind: BinaryKind,
        method: CliInstallMethodId,
    ) -> Result<BinaryStatus, WireError> {
        self.runtime
            .settings()
            .install_tool(kind, method)
            .await
            .wire()
    }

    async fn get_app_settings(&self) -> Result<AppSettings, WireError> {
        Ok(self.runtime.settings().get().await)
    }

    async fn set_app_settings(&self, mut settings: AppSettings) -> Result<AppSettings, WireError> {
        let before = self.runtime.settings().get().await;
        hyprlayer_core::storage_path::check_changed(&before, &settings, self.runtime.home_dir())
            .wire()?;
        if !self.peer_supports_harness(Harness::Antigravity) {
            settings.providers.antigravity = before.providers.antigravity.clone();
        }
        if let Some(prev) = before.agent_control.lead.as_ref().and_then(|l| l.harness)
            && !self.peer_supports_lead_harness(prev)
            && let Some(lead) = settings.agent_control.lead.as_mut()
            && lead.harness.is_none()
        {
            lead.harness = Some(prev);
        }
        self.runtime.settings().set(settings).await.wire()?;
        Ok(self.runtime.settings().get().await)
    }

    async fn github_username(&self) -> Result<Option<String>, WireError> {
        Ok(self.runtime.settings().github_username().await)
    }

    async fn account_status(&self) -> Result<AccountStatus, WireError> {
        self.runtime.account().status().await.wire()
    }

    async fn account_start_sign_in(&self, port: u16) -> Result<SignInStart, WireError> {
        self.runtime.account().start_sign_in(port).await.wire()
    }

    async fn account_finish_sign_in(
        &self,
        state: String,
        code: String,
    ) -> Result<AccountStatus, WireError> {
        self.runtime
            .account()
            .finish_sign_in(&state, &code)
            .await
            .wire()
    }

    async fn account_sign_out(&self) -> Result<AccountStatus, WireError> {
        self.runtime.account().sign_out().await.wire()
    }

    async fn default_username(&self) -> Result<String, WireError> {
        Ok(self.runtime.settings().default_username().await)
    }

    async fn claude_sync_models(
        &self,
        add: Vec<String>,
        seen: Vec<String>,
    ) -> Result<AppSettings, WireError> {
        let updated = self
            .runtime
            .settings()
            .update(|s| {
                let claude = &mut s.providers.claude;
                if let Some(visible) = claude.visible_models.as_mut() {
                    for key in &add {
                        if !visible.contains(key) {
                            visible.push(key.clone());
                        }
                    }
                }
                claude.seen_model_keys = Some(seen);
            })
            .await
            .wire()?;
        Ok(updated)
    }

    async fn set_quit_confirm(&self, confirm: bool) -> Result<(), WireError> {
        self.runtime
            .settings()
            .update(|s| s.quit.confirm = confirm)
            .await
            .wire()?;
        Ok(())
    }

    async fn default_shell_name(&self) -> Result<String, WireError> {
        Ok(default_shell()
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("shell")
            .to_string())
    }

    async fn opencode_catalog(&self, force: bool) -> Result<OpencodeCatalog, WireError> {
        self.runtime
            .providers()
            .opencode_catalog(force)
            .await
            .wire()
    }

    async fn opencode_auth_list(&self) -> Result<Vec<OpencodeAuthEntry>, WireError> {
        self.runtime.providers().opencode_auth_list().await.wire()
    }

    async fn opencode_set_provider_key(
        &self,
        provider: String,
        key: String,
    ) -> Result<Vec<OpencodeAuthEntry>, WireError> {
        self.runtime
            .providers()
            .opencode_set_provider_key(&provider, &key)
            .await
            .wire()
    }

    async fn opencode_remove_provider(
        &self,
        provider: String,
    ) -> Result<Vec<OpencodeAuthEntry>, WireError> {
        self.runtime
            .providers()
            .opencode_remove_provider(&provider)
            .await
            .wire()
    }

    async fn opencode_sign_in_methods(&self) -> Result<Vec<OpencodeSignInMethod>, WireError> {
        self.runtime
            .providers()
            .opencode_sign_in_methods()
            .await
            .wire()
    }

    async fn opencode_begin_sign_in(
        &self,
        provider: String,
        method_id: String,
    ) -> Result<OpencodeSignInAttempt, WireError> {
        self.runtime
            .providers()
            .opencode_begin_sign_in(&provider, &method_id)
            .await
            .wire()
    }

    async fn opencode_sign_in_status(
        &self,
        provider: String,
        attempt_id: String,
    ) -> Result<OpencodeSignInStatus, WireError> {
        self.runtime
            .providers()
            .opencode_sign_in_status(&provider, &attempt_id)
            .await
            .wire()
    }

    async fn opencode_complete_sign_in(
        &self,
        provider: String,
        attempt_id: String,
        code: String,
    ) -> Result<OpencodeSignInStatus, WireError> {
        self.runtime
            .providers()
            .opencode_complete_sign_in(&provider, &attempt_id, &code)
            .await
            .wire()
    }

    async fn opencode_cancel_sign_in(
        &self,
        provider: String,
        attempt_id: String,
    ) -> Result<(), WireError> {
        self.runtime
            .providers()
            .opencode_cancel_sign_in(&provider, &attempt_id)
            .await
            .wire()
    }

    async fn set_opencode_default_model(&self, model: Option<String>) -> Result<(), WireError> {
        self.runtime
            .providers()
            .opencode_set_default_model(model)
            .await
            .wire()
    }

    async fn install_opencode(&self) -> Result<(), WireError> {
        self.runtime.settings().install_opencode().await.wire()
    }

    async fn claude_auth_status(&self) -> Result<ClaudeAuthStatus, WireError> {
        self.runtime.providers().claude_auth_status().await.wire()
    }

    async fn claude_probe(&self) -> Result<ClaudeProbe, WireError> {
        self.runtime.providers().claude_probe().await.wire()
    }

    async fn codex_probe(&self) -> Result<CodexProbe, WireError> {
        self.runtime.providers().codex_probe().await.wire()
    }

    async fn antigravity_probe(&self) -> Result<AntigravityProbe, WireError> {
        self.runtime.providers().antigravity_probe().await.wire()
    }

    async fn codex_login_with_api_key(&self, api_key: String) -> Result<CodexProbe, WireError> {
        self.runtime
            .providers()
            .codex_login_with_api_key(api_key)
            .await
            .wire()
    }

    async fn codex_logout(&self) -> Result<CodexProbe, WireError> {
        self.runtime.providers().codex_logout().await.wire()
    }

    async fn get_lead_codex_sign_in(
        &self,
        session_id: String,
    ) -> Result<LeadCodexSignIn, WireError> {
        self.runtime
            .sessions()
            .lead_codex_sign_in(&session_id)
            .await
            .wire()
    }

    async fn ollama_status(&self) -> Result<OllamaStatus, WireError> {
        self.runtime.providers().ollama_status().await.wire()
    }

    async fn ollama_set_endpoint(
        &self,
        endpoint: Option<String>,
    ) -> Result<OllamaStatus, WireError> {
        let status = self
            .runtime
            .providers()
            .ollama_set_endpoint(endpoint)
            .await
            .wire()?;
        self.runtime.providers().invalidate_opencode_server().await;
        Ok(status)
    }

    async fn ollama_set_selected_models(&self, models: Vec<String>) -> Result<(), WireError> {
        self.runtime
            .providers()
            .ollama_set_selected_models(models)
            .await
            .wire()?;
        self.runtime.providers().invalidate_opencode_server().await;
        Ok(())
    }

    async fn ollama_set_default_model(&self, model: Option<String>) -> Result<(), WireError> {
        self.runtime
            .providers()
            .ollama_set_default_model(model)
            .await
            .wire()
    }

    async fn generate_title_claude(
        &self,
        flag: String,
        prompt: String,
    ) -> Result<String, WireError> {
        self.runtime
            .providers()
            .generate_title_claude(&flag, &prompt)
            .await
            .wire()
    }

    async fn generate_title_opencode(
        &self,
        model: String,
        prompt: String,
    ) -> Result<String, WireError> {
        self.runtime
            .providers()
            .generate_title_opencode(&model, &prompt)
            .await
            .wire()
    }

    async fn generate_title_codex(
        &self,
        model: String,
        prompt: String,
    ) -> Result<String, WireError> {
        self.runtime
            .providers()
            .generate_title_codex(&model, &prompt)
            .await
            .wire()
    }

    async fn terminal_write(&self, terminal_id: String, data: String) -> Result<(), WireError> {
        self.runtime
            .terminals()
            .write(WriteTerminalRequest {
                terminal_id,
                data,
                viewer: self.viewer(),
            })
            .await
            .wire()
    }

    async fn terminal_resize(
        &self,
        terminal_id: String,
        cols: u16,
        rows: u16,
    ) -> Result<(), WireError> {
        self.runtime
            .terminals()
            .resize(ResizeTerminalRequest {
                terminal_id,
                cols,
                rows,
                viewer: self.viewer(),
            })
            .await
            .wire()
    }

    async fn terminal_focus(&self, terminal_id: String) -> Result<(), WireError> {
        let viewer = connection("terminal_focus")?;
        self.runtime
            .terminals()
            .focus(FocusTerminalRequest {
                terminal_id,
                viewer,
            })
            .await
            .wire()
    }

    async fn terminal_take_size(&self, terminal_id: String) -> Result<(), WireError> {
        let viewer = connection("terminal_take_size")?;
        self.runtime
            .terminals()
            .take_size(FocusTerminalRequest {
                terminal_id,
                viewer,
            })
            .await
            .wire()
    }

    async fn terminal_theme(&self, theme: TerminalTheme) -> Result<(), WireError> {
        let viewer = connection("terminal_theme")?;
        self.clients.set_terminal_theme(viewer, theme);
        self.runtime.terminals().set_theme(viewer, theme).await;
        Ok(())
    }

    async fn terminal_frame_ack(&self, stream_id: u64, seq: u64) -> Result<(), WireError> {
        let conn = connection("terminal_frame_ack")?;
        self.streams().ack_frame(conn, stream_id, seq);
        Ok(())
    }

    async fn terminal_close(&self, terminal_id: String) -> Result<(), WireError> {
        self.runtime
            .terminals()
            .close(CloseTerminalRequest { terminal_id })
            .await
            .wire()
    }

    async fn agent_resize(
        &self,
        terminal_id: String,
        cols: u16,
        rows: u16,
    ) -> Result<(), WireError> {
        self.runtime
            .terminals()
            .resize_agent(ResizeAgentTerminalRequest {
                terminal_id,
                cols,
                rows,
                viewer: self.viewer(),
                frames: self.renders_frames(),
            })
            .await
            .wire()
    }

    async fn capture_agent_session(
        &self,
        workstream_id: String,
        engine_id: String,
        after_ms: f64,
        exclude: Vec<String>,
    ) -> Result<Option<String>, WireError> {
        self.runtime
            .terminals()
            .capture_session(CaptureSessionRequest {
                workstream_id,
                engine_id,
                after_ms,
                exclude,
            })
            .await
            .wire()
    }

    async fn mint_codex_session(
        &self,
        workstream_id: String,
        command: String,
    ) -> Result<Option<String>, WireError> {
        self.runtime
            .terminals()
            .mint_codex_session(MintCodexSessionRequest {
                workstream_id,
                command,
            })
            .await
            .wire()
    }

    async fn agent_session_exists(
        &self,
        workstream_id: String,
        engine_id: String,
        session_id: String,
    ) -> Result<bool, WireError> {
        self.runtime
            .terminals()
            .session_exists(SessionExistsRequest {
                workstream_id,
                engine_id,
                session_id,
            })
            .await
            .wire()
    }

    async fn report_agent_signal(
        &self,
        token: String,
        signal: AgentSignal,
    ) -> Result<(), WireError> {
        self.runtime
            .agent_control()
            .report_signal(&token, &signal)
            .await;
        Ok(())
    }

    async fn report_agent_status(
        &self,
        token: String,
        report: AgentStatusReport,
    ) -> Result<(), WireError> {
        self.runtime.agent_control().report_status(&token, report);
        Ok(())
    }

    async fn hold_agent_permission(
        &self,
        token: String,
        signal: AgentSignal,
        input: serde_json::Value,
    ) -> Result<Option<PermissionDecision>, WireError> {
        Ok(self
            .runtime
            .agent_control()
            .hold_permission(&token, &signal, input)
            .await)
    }

    async fn model_switch_pending(&self, token: String) -> Result<bool, WireError> {
        Ok(self.runtime.agent_control().model_switch_pending(&token))
    }

    async fn claude_worktree(
        &self,
        token: String,
        event: ClaudeWorktreeEvent,
    ) -> Result<ClaudeWorktreeAnswer, WireError> {
        let identity = match self.runtime.agent_control().identify(&token) {
            Ok(identity) => identity,
            Err(e) => {
                tracing::info!("claude's {event:?} is not hyprlayer's: {e}");
                return Ok(ClaudeWorktreeAnswer::Fallback);
            }
        };
        let workstreams = self.runtime.workstreams();
        let by = StartedBy::caller(Some(&identity));
        let answer = match event {
            ClaudeWorktreeEvent::Create {
                name,
                cwd,
                session_id,
            } => match workstreams
                .create_for_claude(&identity, name, &cwd, session_id)
                .await
            {
                Ok(created) => {
                    if !created.reused {
                        self.setup_detached(created.item.clone(), by);
                    }
                    ClaudeWorktreeAnswer::Path(created.item.worktree_path)
                }
                Err(e) => {
                    tracing::info!("claude makes its own worktree from {cwd}: {e}");
                    ClaudeWorktreeAnswer::Fallback
                }
            },
            ClaudeWorktreeEvent::Remove { worktree_path } => self.archive_detached(
                workstreams.claude_removed(&identity, worktree_path).await,
                by,
            ),
            ClaudeWorktreeEvent::SubagentStop { agent_id } => self.archive_detached(
                workstreams
                    .claude_subagent_stopped(&identity, agent_id)
                    .await,
                by,
            ),
        };
        Ok(answer)
    }

    async fn pty_agent_set_model(
        &self,
        terminal_id: String,
        model: String,
    ) -> Result<PtyControlOutcome, WireError> {
        self.runtime
            .pty_controls()
            .set_model(&terminal_id, &model)
            .await
            .wire()
    }

    async fn pty_agent_set_effort(
        &self,
        terminal_id: String,
        effort: String,
    ) -> Result<(), WireError> {
        self.runtime
            .pty_controls()
            .set_effort(&terminal_id, &effort)
            .await
            .wire()
    }

    async fn pty_agent_set_permission_mode(
        &self,
        terminal_id: String,
        mode: String,
    ) -> Result<(), WireError> {
        self.runtime
            .pty_controls()
            .set_permission_mode(&terminal_id, &mode)
            .await
            .wire()
    }

    async fn list_pty_agents(
        &self,
        workstream_id: Option<String>,
    ) -> Result<Vec<PtyAgent>, WireError> {
        Ok(self
            .runtime
            .terminals()
            .list_pty_agents(workstream_id.as_deref()))
    }

    async fn list_stopped_pty_agents(&self) -> Result<Vec<PtyAgent>, WireError> {
        self.runtime
            .agent_control()
            .list_stopped_pty_agents()
            .await
            .wire()
    }

    async fn restart_pty_agent(&self, terminal_id: String) -> Result<(), WireError> {
        self.runtime
            .agent_control()
            .restart_pty_agent(&terminal_id)
            .await
            .wire()
    }

    /// `true`: idle, and the gate stays closed while the connection stops the server once this
    /// answer is written. `false`: something is in progress, and nothing was stopped.
    async fn shutdown_when_idle(&self) -> Result<bool, WireError> {
        let Some(closed) = self.admission.close(DRAIN).await else {
            return Ok(false);
        };
        let idle = self.idle_for_swap().await? && !closed.knocked();
        if idle {
            closed.keep();
        }
        Ok(idle)
    }

    /// Tags the connection before the level check, so at `off` its later calls are still refused as an agent's.
    async fn announce_agent(&self, token: String) -> Result<AgentWhoami, WireError> {
        let conn = connection("announce_agent")?;
        let control = self.runtime.agent_control();
        let identity = control.identify(&token).wire()?;
        self.clients.tag_agent(conn, token);
        if control.level_of(&identity).await == AgentControlLevel::Off {
            return Err(wire_error(CoreError::AgentControlOff));
        }
        Ok(control.whoami(&identity).await)
    }

    async fn notify_user(&self, title: String, body: String) -> Result<(), WireError> {
        let identity = self.agent_identity("notify_user")?;
        self.runtime.agent_control().notify(&identity, title, body);
        Ok(())
    }

    async fn request_attention(&self, reason: String) -> Result<(), WireError> {
        let identity = self.agent_identity("request_attention")?;
        self.runtime
            .agent_control()
            .request_attention(&identity, reason)
            .await;
        Ok(())
    }

    async fn spawn_session(&self, request: SpawnSessionRequest) -> Result<Session, WireError> {
        let identity = self.agent_identity("spawn_session")?;
        self.runtime
            .agent_control()
            .spawn_session(&identity, request)
            .await
            .wire()
    }

    async fn spawn_agent(&self, request: SpawnSessionRequest) -> Result<SpawnedAgent, WireError> {
        let identity = self.agent_identity("spawn_agent")?;
        self.runtime
            .agent_control()
            .spawn_agent(&identity, request)
            .await
            .wire()
    }

    async fn wait_session(
        &self,
        session_id: String,
        until: WaitUntil,
        timeout_ms: u32,
    ) -> Result<WaitOutcome, WireError> {
        let identity = self.agent_identity("wait_session")?;
        self.runtime
            .agent_control()
            .wait_session(&identity, &session_id, until, timeout_ms)
            .await
            .wire()
    }

    async fn send_agent_message(
        &self,
        session_id: String,
        text: String,
        interrupt: bool,
    ) -> Result<MessageDelivery, WireError> {
        let identity = self.agent_identity("send_agent_message")?;
        self.runtime
            .agent_control()
            .send_message(&identity, &session_id, &text, interrupt)
            .await
            .wire()
    }

    async fn spawn_pty_agent(&self, request: SpawnPtyAgentRequest) -> Result<PtyAgent, WireError> {
        let identity = self.agent_identity("spawn_pty_agent")?;
        self.runtime
            .agent_control()
            .spawn_pty_agent(&identity, request)
            .await
            .wire()
    }

    async fn send_pty_message(
        &self,
        terminal_id: String,
        text: String,
        interrupt: bool,
    ) -> Result<MessageDelivery, WireError> {
        let identity = self.agent_identity("send_pty_message")?;
        self.runtime
            .agent_control()
            .send_pty_message(&identity, &terminal_id, &text, interrupt)
            .await
            .wire()
    }

    async fn read_terminal(&self, terminal_id: String, lines: u32) -> Result<String, WireError> {
        let identity = self.agent_identity("read_terminal")?;
        self.runtime
            .agent_control()
            .read_terminal(&identity, &terminal_id, lines)
            .await
            .wire()
    }

    async fn read_session_prompts(
        &self,
        session_id: String,
    ) -> Result<Vec<PendingPrompt>, WireError> {
        let identity = self.agent_identity("read_session_prompts")?;
        self.runtime
            .agent_control()
            .read_session_prompts(&identity, &session_id)
            .await
            .wire()
    }

    async fn read_pty_prompt(&self, terminal_id: String) -> Result<ScreenPrompt, WireError> {
        let identity = self.agent_identity("read_pty_prompt")?;
        self.runtime
            .agent_control()
            .read_pty_prompt(&identity, &terminal_id)
            .await
            .wire()
    }

    async fn answer_prompt(&self, answer: PromptAnswer) -> Result<(), WireError> {
        let identity = self.agent_identity("answer_prompt")?;
        self.runtime
            .agent_control()
            .answer_prompt(&identity, answer)
            .await
            .wire()
    }

    async fn wait_pty_agent(
        &self,
        terminal_id: String,
        until: WaitUntil,
        timeout_ms: u32,
    ) -> Result<WaitOutcome, WireError> {
        let identity = self.agent_identity("wait_pty_agent")?;
        self.runtime
            .agent_control()
            .wait_pty_agent(&identity, &terminal_id, until, timeout_ms)
            .await
            .wire()
    }

    async fn interrupt_pty_agent(&self, terminal_id: String) -> Result<(), WireError> {
        let identity = self.agent_identity("interrupt_pty_agent")?;
        self.runtime
            .agent_control()
            .interrupt_pty_agent(&identity, &terminal_id)
            .await
            .wire()
    }

    async fn kill_pty_agent(&self, terminal_id: String) -> Result<(), WireError> {
        let identity = self.agent_identity("kill_pty_agent")?;
        self.runtime
            .agent_control()
            .kill_pty_agent(&identity, &terminal_id)
            .await
            .wire()
    }

    async fn set_pty_agent_title(
        &self,
        terminal_id: String,
        title: String,
    ) -> Result<(), WireError> {
        let identity = self.agent_identity("set_pty_agent_title")?;
        self.runtime
            .agent_control()
            .set_pty_agent_title(&identity, &terminal_id, &title)
            .await
            .wire()
    }

    async fn archive_workstream_for_agent(
        &self,
        workstream_id: String,
        include_children: bool,
    ) -> Result<ArchiveReport, WireError> {
        let identity = self.agent_identity("archive_workstream_for_agent")?;
        self.runtime
            .agent_control()
            .archive_workstream(&identity, &workstream_id, include_children)
            .await
            .wire()
    }

    async fn request_reveal(&self, target: RevealTarget) -> Result<(), WireError> {
        let identity = self.agent_identity("request_reveal")?;
        self.runtime.agent_control().reveal(&identity, target);
        Ok(())
    }

    async fn wake_when(
        &self,
        condition: WakeCondition,
        timeout_ms: Option<u32>,
    ) -> Result<Wake, WireError> {
        let identity = self.agent_identity("wake_when")?;
        self.runtime
            .agent_control()
            .wake_when(&identity, condition, timeout_ms)
            .await
            .wire()
    }

    async fn list_wakes(&self) -> Result<Vec<Wake>, WireError> {
        let identity = self.agent_identity("list_wakes")?;
        Ok(self.runtime.agent_control().list_wakes(&identity))
    }

    async fn cancel_wake(&self, wake_id: String) -> Result<(), WireError> {
        let identity = self.agent_identity("cancel_wake")?;
        self.runtime
            .agent_control()
            .cancel_wake(&identity, &wake_id)
            .wire()
    }

    async fn get_scripts(&self, project_path: String) -> Result<ScriptSettings, WireError> {
        self.runtime
            .scripts()
            .settings(ScriptSettingsRequest {
                project_path,
                set: None,
            })
            .await
            .wire()
    }

    async fn set_scripts(
        &self,
        project_path: String,
        scripts: ScriptSettings,
    ) -> Result<(), WireError> {
        self.runtime
            .scripts()
            .settings(ScriptSettingsRequest {
                project_path,
                set: Some(scripts),
            })
            .await
            .wire()?;
        Ok(())
    }

    /// No stream; the output stays readable through `get_script_output`.
    async fn script_start(&self, workstream_id: String, kind: ScriptKind) -> Result<(), WireError> {
        self.runtime
            .scripts()
            .run(RunScriptRequest {
                workstream_id,
                kind,
                cols: 120,
                rows: 32,
                by: self.started_by()?,
            })
            .await
            .wire()?;
        Ok(())
    }

    async fn script_stop(&self, workstream_id: String) -> Result<(), WireError> {
        self.runtime
            .scripts()
            .stop(StopScriptRequest { workstream_id })
            .await
            .wire()
    }

    async fn get_script_runtime(&self, workstream_id: String) -> Result<ScriptRuntime, WireError> {
        self.runtime
            .scripts()
            .runtime(ScriptRuntimeRequest { workstream_id })
            .await
            .wire()
    }

    async fn list_running_scripts(&self) -> Result<Vec<String>, WireError> {
        self.runtime.scripts().running_ids().await.wire()
    }

    async fn get_script_output(
        &self,
        workstream_id: String,
        kind: ScriptKind,
    ) -> Result<Option<String>, WireError> {
        self.runtime
            .scripts()
            .output(ScriptOutputRequest {
                workstream_id,
                kind,
                clear: false,
                terminal_id: None,
            })
            .await
            .wire()
    }

    async fn script_clear_output(
        &self,
        workstream_id: String,
        kind: ScriptKind,
        terminal_id: Option<String>,
    ) -> Result<(), WireError> {
        self.runtime
            .scripts()
            .output(ScriptOutputRequest {
                workstream_id,
                kind,
                clear: true,
                terminal_id,
            })
            .await
            .wire()?;
        Ok(())
    }

    async fn get_setup_status(&self) -> Result<SetupStatus, WireError> {
        let status = self.runtime.setup().status().await.wire()?;
        Ok(self.compat_setup_status(status))
    }

    async fn resolve_agent_conflicts(
        &self,
        replace: Vec<String>,
        keep: Vec<String>,
        backup: bool,
    ) -> Result<ConflictResolution, WireError> {
        self.runtime
            .setup()
            .resolve_agent_conflicts(&replace, &keep, backup)
            .await
            .wire()
    }

    async fn replace_edited_agents(&self, seen: Vec<String>) -> Result<BundleInstall, WireError> {
        self.runtime.agents().replace_edited(&seen).await.wire()
    }

    async fn reinstall_agents_anyway(&self) -> Result<BundleInstall, WireError> {
        self.runtime.agents().reinstall_anyway().await.wire()
    }

    async fn check_thoughts_location(
        &self,
        path: String,
    ) -> Result<Option<FolderProblem>, WireError> {
        self.runtime
            .setup()
            .check_thoughts_location(&path)
            .await
            .wire()
    }

    async fn get_ai_status(&self) -> Result<AiStatus, WireError> {
        self.runtime.projects().ai_status().await.wire()
    }

    async fn probe_default_thoughts(&self) -> Result<ThoughtsProbe, WireError> {
        Ok(self.runtime.projects().probe_default_thoughts())
    }

    async fn init_thoughts_repo(
        &self,
        user: String,
        source: ThoughtsSource,
    ) -> Result<BootstrapResult, WireError> {
        let result = self
            .runtime
            .projects()
            .run_onboarding(RunOnboardingRequest { user, source })
            .await
            .wire()?;
        Ok(self.compat_bootstrap(result))
    }

    async fn preview_prompt_import(
        &self,
        source: String,
        taken_chords: Vec<String>,
    ) -> Result<PromptImportPreview, WireError> {
        self.runtime
            .prompts()
            .preview_import(PromptImportRequest {
                source,
                taken_chords,
            })
            .await
            .wire()
    }

    async fn apply_prompt_import(
        &self,
        decision: PromptImportDecision,
    ) -> Result<PromptImportResult, WireError> {
        self.runtime.prompts().apply_import(decision).await.wire()
    }

    async fn export_prompts(
        &self,
        request: PromptExportRequest,
    ) -> Result<PromptExportResult, WireError> {
        self.runtime.prompts().export(request).await.wire()
    }

    async fn list_agent_files(
        &self,
        project_path: Option<String>,
    ) -> Result<Vec<AgentFile>, WireError> {
        self.runtime.agents().list(project_path).await.wire()
    }

    async fn save_agent_file(&self, agent: AgentFile) -> Result<AgentFile, WireError> {
        self.runtime.agents().save(agent).await.wire()
    }

    async fn delete_agent_file(&self, path: String) -> Result<(), WireError> {
        self.runtime.agents().delete(path).await.wire()
    }

    async fn new_agent_file_path(
        &self,
        name: String,
        source: String,
        project_path: Option<String>,
    ) -> Result<Option<String>, WireError> {
        self.runtime
            .agents()
            .new_file_path(name, source, project_path)
            .await
            .wire()
    }

    async fn agent_context_files(
        &self,
        project_path: Option<String>,
    ) -> Result<Vec<AgentContextFile>, WireError> {
        self.runtime
            .agents()
            .context_files(project_path)
            .await
            .wire()
    }

    async fn agent_mcp_servers(
        &self,
        project_path: Option<String>,
    ) -> Result<Vec<AgentMcpServer>, WireError> {
        self.runtime.agents().mcp_servers(project_path).await.wire()
    }

    async fn agent_skills(
        &self,
        project_path: Option<String>,
    ) -> Result<Vec<AgentSkill>, WireError> {
        self.runtime.agents().skills(project_path).await.wire()
    }

    async fn list_skill_files(
        &self,
        project_path: Option<String>,
    ) -> Result<Vec<SkillFile>, WireError> {
        self.runtime.skills().list(project_path).await.wire()
    }

    async fn read_skill_file(
        &self,
        project_path: Option<String>,
        path: String,
    ) -> Result<String, WireError> {
        self.runtime
            .skills()
            .read_file(project_path, path)
            .await
            .wire()
    }

    async fn read_skill_asset(
        &self,
        project_path: Option<String>,
        skill_path: String,
        rel_path: String,
    ) -> Result<SkillAssetText, WireError> {
        self.runtime
            .skills()
            .read_asset(project_path, skill_path, rel_path)
            .await
            .wire()
    }

    async fn preview_skill_install(
        &self,
        project_path: Option<String>,
        source: SkillSourceInput,
    ) -> Result<SkillInstallPreview, WireError> {
        self.runtime
            .skills()
            .preview_install(project_path, source)
            .await
            .wire()
    }

    async fn install_skill(
        &self,
        project_path: Option<String>,
        token: String,
        scope: SkillScope,
        targets: Vec<SkillTarget>,
    ) -> Result<SkillInstallReport, WireError> {
        self.runtime
            .skills()
            .install(project_path, token, scope, targets)
            .await
            .wire()
    }

    async fn remove_skill(
        &self,
        project_path: Option<String>,
        scope: SkillScope,
        name: String,
    ) -> Result<(), WireError> {
        self.runtime
            .skills()
            .remove(project_path, scope, name)
            .await
            .wire()
    }

    async fn search_skill_source(
        &self,
        query: String,
    ) -> Result<Vec<SkillSearchResult>, WireError> {
        self.runtime.skills().search(query).await.wire()
    }

    async fn skill_leaderboard(
        &self,
        view: SkillsShView,
        page: u32,
    ) -> Result<SkillLeaderboardPage, WireError> {
        self.runtime.skills().leaderboard(view, page).await.wire()
    }

    async fn skill_owner_search(
        &self,
        owner: String,
        query: String,
    ) -> Result<Vec<SkillSearchResult>, WireError> {
        self.runtime
            .skills()
            .search_owner(owner, query)
            .await
            .wire()
    }

    async fn list_skill_locks(
        &self,
        project_path: Option<String>,
    ) -> Result<Vec<SkillLockStatus>, WireError> {
        self.runtime.skills().lock_status(project_path).await.wire()
    }

    async fn check_skill_updates(
        &self,
        project_path: Option<String>,
    ) -> Result<Vec<SkillUpdate>, WireError> {
        self.runtime
            .skills()
            .check_updates(project_path)
            .await
            .wire()
    }

    async fn preview_skill_update(
        &self,
        project_path: Option<String>,
        scope: SkillScope,
        name: String,
    ) -> Result<SkillInstallPreview, WireError> {
        self.runtime
            .skills()
            .preview_update(project_path, scope, name)
            .await
            .wire()
    }

    async fn restore_skills(
        &self,
        project_path: Option<String>,
        scope: SkillScope,
    ) -> Result<SkillRestoreReport, WireError> {
        self.runtime
            .skills()
            .restore(project_path, scope)
            .await
            .wire()
    }

    async fn list_skillfish_candidates(
        &self,
        project_path: Option<String>,
    ) -> Result<Vec<SkillfishCandidate>, WireError> {
        self.runtime
            .skills()
            .list_skillfish_candidates(project_path)
            .await
            .wire()
    }

    async fn agent_harness_counts(&self) -> Result<Vec<HarnessCounts>, WireError> {
        self.runtime.agents().harness_counts().await.wire()
    }

    async fn export_agent_file(
        &self,
        agent: AgentFile,
        overlay: AgentOverlay,
    ) -> Result<String, WireError> {
        self.runtime.agents().export(agent, overlay).await.wire()
    }

    async fn agent_bundle_status(&self) -> Result<BundleStatus, WireError> {
        self.runtime.agents().bundle_status().await.wire()
    }

    async fn update_agent_bundle(&self) -> Result<BundleReport, WireError> {
        self.runtime.agents().update_bundle().await.wire()
    }

    async fn agent_bundle_versions(&self) -> Result<AiVersions, WireError> {
        self.runtime.agents().bundle_versions().await.wire()
    }

    async fn install_agent_bundle_version(
        &self,
        version: Option<String>,
    ) -> Result<BundleInstall, WireError> {
        self.runtime
            .agents()
            .install_bundle_version(version)
            .await
            .wire()
    }

    async fn repair_agent_bundle(&self) -> Result<BundleInstall, WireError> {
        self.runtime.agents().repair_bundle().await.wire()
    }

    async fn worktree_root(&self) -> Result<String, WireError> {
        Ok(self.runtime.worktree_root().to_string_lossy().into_owned())
    }

    async fn set_foreground(&self, foreground: bool) -> Result<(), WireError> {
        self.runtime.set_foreground(foreground);
        Ok(())
    }

    async fn set_env_overlay(&self, vars: BTreeMap<String, String>) -> Result<(), WireError> {
        self.runtime.set_env_overlay(vars);
        Ok(())
    }

    async fn launch_and_converse(&self, session_id: String) -> Result<(), WireError> {
        let Some(params) = crate::streams::take_pending_launch(self, &session_id) else {
            tracing::warn!("session {session_id}: launch requested with no prepared launch");
            return Err(WireError::protocol(format!(
                "no prepared launch for session {session_id}"
            )));
        };
        let started = std::time::Instant::now();
        let launched = self
            .runtime
            .sessions()
            .launch_and_converse(params, self.caller())
            .await;
        match &launched {
            Ok(()) => tracing::debug!(
                "session {session_id}: launch returned after {:?}",
                started.elapsed()
            ),
            Err(e) => tracing::warn!(
                "session {session_id}: launch failed after {:?}: {e}",
                started.elapsed()
            ),
        }
        launched.wire()
    }

    async fn list_leads(&self) -> Result<Vec<LeadView>, WireError> {
        let leads = self.runtime.agent_control().list_leads().await.wire()?;
        Ok(leads
            .into_iter()
            .map(|view| self.compat_lead_view(view))
            .collect())
    }

    async fn lead_memory(
        &self,
        request: LeadMemoryRequest,
    ) -> Result<serde_json::Value, WireError> {
        let identity = self.agent_identity("lead_memory")?;
        self.runtime
            .agent_control()
            .lead_memory(&identity, request)
            .await
            .wire()
    }

    async fn lead_write_scope(&self) -> Result<LeadWriteScope, WireError> {
        let identity = self.agent_identity("lead_write_scope")?;
        self.runtime
            .agent_control()
            .lead_write_scope(&identity)
            .await
            .wire()
    }

    async fn commit_workstream(
        &self,
        workstream_id: String,
        message: String,
        paths: Vec<String>,
    ) -> Result<String, WireError> {
        let identity = self.agent_identity("commit_workstream")?;
        self.runtime
            .agent_control()
            .commit_lead_worktree(&identity, &workstream_id, &message, &paths)
            .await
            .wire()
    }

    async fn send_to_lead(
        &self,
        project_path: String,
        send: LeadSend,
    ) -> Result<String, WireError> {
        self.runtime
            .agent_control()
            .send_to_lead(&project_path, send, self.caller())
            .await
            .wire()
    }

    async fn message_lead(&self, project_path: String, text: String) -> Result<String, WireError> {
        self.runtime
            .agent_control()
            .message_lead(&project_path, &text, self.caller())
            .await
            .wire()
    }

    async fn set_lead_harness(
        &self,
        project_path: String,
        harness: Option<Harness>,
    ) -> Result<LeadView, WireError> {
        let view = self
            .runtime
            .agent_control()
            .set_lead_harness(&project_path, harness)
            .await
            .wire()?;
        Ok(self.compat_lead_view(view))
    }

    async fn set_lead_remote_control(
        &self,
        project_path: String,
        enabled: bool,
    ) -> Result<LeadView, WireError> {
        let view = self
            .runtime
            .agent_control()
            .set_lead_remote_control(&project_path, enabled)
            .await
            .wire()?;
        Ok(self.compat_lead_view(view))
    }

    async fn restart_lead(&self, project_path: String) -> Result<bool, WireError> {
        self.runtime
            .agent_control()
            .restart_lead(&project_path)
            .await
            .wire()
    }

    async fn clear_lead(&self, session_id: String) -> Result<(), WireError> {
        self.runtime
            .agent_control()
            .clear_lead(&session_id)
            .await
            .wire()
    }

    async fn list_lead_queue(&self, project_path: String) -> Result<Vec<LeadQueueItem>, WireError> {
        self.runtime
            .agent_control()
            .lead_queue(&project_path)
            .await
            .wire()
    }

    async fn add_lead_queue_item(
        &self,
        project_path: String,
        title: String,
        summary: String,
    ) -> Result<LeadQueueItem, WireError> {
        self.runtime
            .agent_control()
            .add_lead_queue_item(&project_path, &title, &summary)
            .await
            .wire()
    }

    async fn start_lead_queue_item(
        &self,
        project_path: String,
        id: String,
        workstream_id: String,
    ) -> Result<LeadQueueItem, WireError> {
        self.runtime
            .agent_control()
            .start_lead_queue_item(&project_path, &id, &workstream_id)
            .await
            .wire()
    }

    async fn finish_lead_queue_item(
        &self,
        project_path: String,
        id: String,
    ) -> Result<LeadQueueItem, WireError> {
        self.runtime
            .agent_control()
            .finish_lead_queue_item(&project_path, &id)
            .await
            .wire()
    }

    async fn remove_lead_queue_item(
        &self,
        project_path: String,
        id: String,
    ) -> Result<(), WireError> {
        self.runtime
            .agent_control()
            .remove_lead_queue_item(&project_path, &id)
            .await
            .wire()
    }

    async fn reorder_lead_queue(
        &self,
        project_path: String,
        ids: Vec<String>,
    ) -> Result<(), WireError> {
        self.runtime
            .agent_control()
            .reorder_lead_queue(&project_path, ids)
            .await
            .wire()
    }

    async fn list_peer_leads(&self) -> Result<Vec<LeadPeer>, WireError> {
        let identity = self.agent_identity("list_peer_leads")?;
        self.runtime
            .agent_control()
            .list_peer_leads(&identity)
            .await
            .wire()
    }

    async fn read_lead_thread(&self, thread_id: String) -> Result<LeadThread, WireError> {
        let identity = self.agent_identity("read_lead_thread")?;
        self.runtime
            .agent_control()
            .read_lead_thread(&identity, &thread_id)
            .await
            .wire()
    }

    async fn send_lead_message(
        &self,
        draft: LeadMessageDraft,
    ) -> Result<LeadMessageReceipt, WireError> {
        let identity = self.agent_identity("send_lead_message")?;
        self.runtime
            .agent_control()
            .send_lead_message(&identity, draft)
            .await
            .wire()
    }

    async fn update_lead_handover(
        &self,
        id: String,
        update: LeadHandoverUpdate,
        reason: Option<String>,
    ) -> Result<LeadMessage, WireError> {
        let identity = self.agent_identity("update_lead_handover")?;
        self.runtime
            .agent_control()
            .update_lead_handover(&identity, &id, update, reason.as_deref())
            .await
            .wire()
    }

    async fn list_lead_reviews(&self) -> Result<Vec<LeadReview>, WireError> {
        self.runtime.agent_control().lead_reviews().await.wire()
    }

    async fn decide_lead_review(
        &self,
        message_id: String,
        decision: LeadReviewDecision,
        note: Option<String>,
    ) -> Result<LeadMessage, WireError> {
        let by = self.caller().map(|client| client.device);
        self.runtime
            .agent_control()
            .decide_lead_review(&message_id, decision, by, note.as_deref())
            .await
            .wire()
    }

    async fn list_lead_threads(
        &self,
        project_path: String,
    ) -> Result<Vec<LeadThreadBrief>, WireError> {
        self.runtime
            .agent_control()
            .lead_threads(&project_path)
            .await
            .wire()
    }

    async fn get_lead_thread(&self, thread_id: String) -> Result<LeadThread, WireError> {
        self.runtime
            .agent_control()
            .lead_thread(&thread_id)
            .await
            .wire()
    }

    async fn allow_lead_thread(
        &self,
        thread_id: String,
        allowed: bool,
    ) -> Result<LeadThreadBrief, WireError> {
        self.runtime
            .agent_control()
            .allow_lead_thread(&thread_id, allowed)
            .await
            .wire()
    }

    async fn clear_lead_thread(&self, thread_id: String, up_to_seq: i64) -> Result<(), WireError> {
        self.runtime
            .agent_control()
            .clear_lead_thread(&thread_id, up_to_seq)
            .await
            .wire()
    }

    async fn host_stats(&self) -> Result<HostStats, WireError> {
        self.runtime
            .host_stats()
            .await
            .ok_or_else(|| WireError::internal("host stats are not available on this host"))
    }

    async fn set_watch_open(&self, stream_id: u64, open: bool) -> Result<(), WireError> {
        if let Ok(conn) = crate::CONN.try_with(|conn| *conn) {
            self.streams.watch().set_open(conn, stream_id, open);
        }
        Ok(())
    }
}

pub(crate) enum LeadTarget<'a> {
    Project(&'a str),
    Sitting(&'a str),
    Handoff(&'a str),
    Session(&'a str),
}

fn request_lead_target(body: &Request) -> Option<LeadTarget<'_>> {
    match body {
        Request::MessageLead { project_path, .. } | Request::SendToLead { project_path, .. } => {
            Some(LeadTarget::Project(project_path))
        }
        Request::RestartLead { project_path } => Some(LeadTarget::Sitting(project_path)),
        Request::SendChatMessage { session_id, .. }
        | Request::SendMessageNow { session_id, .. } => Some(LeadTarget::Handoff(session_id)),
        Request::SendUserMessage { session_id, .. }
        | Request::SendQueuedNow { session_id }
        | Request::RespondPermission { session_id, .. }
        | Request::AnswerQuestion { session_id, .. }
        | Request::ClearLead { session_id }
        | Request::LaunchAndConverse { session_id }
        | Request::SetSessionModel { session_id, .. }
        | Request::SetSessionEffort { session_id, .. }
        | Request::SetSessionHarness { session_id, .. }
        | Request::SetSessionPermissionMode { session_id, .. } => {
            Some(LeadTarget::Session(session_id))
        }
        _ => None,
    }
}

fn inline_image(lookup: SessionImageLookup) -> SessionImage {
    match lookup {
        SessionImageLookup::Found {
            format,
            bytes,
            width,
            height,
            ..
        } => SessionImage::Found {
            format,
            data: B64.encode(bytes),
            width,
            height,
        },
        SessionImageLookup::Missing => SessionImage::Missing,
        SessionImageLookup::TooLarge { bytes } => SessionImage::TooLarge { bytes },
        SessionImageLookup::Unsupported => SessionImage::Unsupported,
        SessionImageLookup::Unreferenced => SessionImage::Unreferenced,
    }
}

fn image_answer(lookup: SessionImageLookup, respond: fn(SessionImage) -> Response) -> Answer {
    match lookup {
        SessionImageLookup::Found {
            format,
            bytes,
            width,
            height,
            hold,
        } => Answer::Base64 {
            envelope: respond(SessionImage::Found {
                format,
                data: String::new(),
                width,
                height,
            }),
            raw: bytes,
            hold: Some(hold),
        },
        refusal => Answer::Response(respond(inline_image(refusal))),
    }
}
