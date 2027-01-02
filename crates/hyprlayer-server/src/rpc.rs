//! The command table: one line per request/response command, generating the
//! `Request` and `Response` enums, the server's `Dispatch` trait, and the typed
//! methods on `RpcClient`. It lives here rather than in `hyprlayer-proto`
//! because its types are core's (ADR-0009, Phase 2 note).
//!
//! Arguments mirror the RPC wire contract; results are the core service's own
//! DTOs where one exists, or one of the mirror structs below where the desktop
//! used to assemble the view itself.

use std::collections::BTreeMap;

use hyprlayer_core::agents::{
    AgentContextFile, AgentFile, AgentMcpServer, AgentOverlay, HarnessCounts,
};
use hyprlayer_core::antigravity::AntigravityProbe;
use hyprlayer_core::branch_prefix::{BranchPrefix, PrefixSource};
use hyprlayer_core::claude::{ClaudeProbe, PermissionMode};
use hyprlayer_core::codex::CodexProbe;
use hyprlayer_core::config::ThoughtsProfile;
use hyprlayer_core::docs::frontmatter::FmPatch;
use hyprlayer_core::gitops::{
    CommitEntry, DirEntry, FileSides, GitFileEntry, ThoughtsRepoStatus, WorktreeGitStatus,
};
use hyprlayer_core::hyprcli::{AiStatus, AiVersions, CliUpdateCheck, ConflictResolution};
use hyprlayer_core::index::{DocCounts, DocMeta, QueryResult, ThoughtQuery};
use hyprlayer_core::models::ProjectIcon;
use hyprlayer_core::models::goal::{Goal, GoalDetail, GoalSpec};
use hyprlayer_core::models::session::QuestionAnswers;
use hyprlayer_core::models::{ReleaseNotes, SkillScope, SkillTarget};
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::opencode::config::{
    OpencodeAuthEntry, OpencodeSignInAttempt, OpencodeSignInMethod, OpencodeSignInStatus,
};
use hyprlayer_core::pr::{MergeMethod, PrLookup, PrStatus, PrSummary};
use hyprlayer_core::process::binaries::{BinaryKind, BinaryStatus};
use hyprlayer_core::repo_settings::ScriptSettings;
use hyprlayer_core::repos::{GithubRepo, RepoPathStatus};
use hyprlayer_core::review::diff::{ReviewFileList, ReviewFileSides};
use hyprlayer_core::runtime::account::{AccountStatus, SignInStart};
use hyprlayer_core::runtime::agents::{BundleInstall, BundleReport, BundleStatus};
use hyprlayer_core::runtime::avatars::AvatarFormat;
use hyprlayer_core::runtime::cli_auto_update::CliAutoUpdateOutcome;
use hyprlayer_core::runtime::goals::{DeriveGoalRequest, GoalPatch, StartGoalRequest};
use hyprlayer_core::runtime::image_format::ImageFormat;
use hyprlayer_core::runtime::image_scale::ImageFit;
use hyprlayer_core::runtime::library::{
    CreateDocumentRequest, Document, FrontmatterEdit, RelatedLink,
};
use hyprlayer_core::runtime::projects::{
    BackendHealth, BootstrapResult, CreateProjectRequest, DirListing, GithubOwnersOutcome,
    ProjectInspection, ProjectView, SyncThoughtsResult, ThoughtsProbe, ThoughtsSource,
};
use hyprlayer_core::runtime::prompts::{
    PromptExportRequest, PromptExportResult, PromptImportDecision, PromptImportPreview,
    PromptImportResult,
};
use hyprlayer_core::runtime::providers::{ClaudeAuthStatus, OllamaStatus, ValidationSummary};
use hyprlayer_core::runtime::reviews::{
    AddReviewCommentRequest, ReviewComment, ReviewView, SetReviewFileViewedRequest,
    SubmitReviewRequest, SubmitReviewResult,
};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::runtime::settings_service::{
    CliInstallMethod, CliInstallMethodId, CliUpdateResult, ToolInstallMethods,
};
use hyprlayer_core::runtime::setup::{FolderProblem, SetupStatus};
use hyprlayer_core::runtime::workstreams::{
    ArchiveCleanupReport, ArchiveInfo, BranchRename, ProjectMemory, WorkstreamBases,
};
use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::skill_sources::skills_sh::{
    SkillLeaderboardPage, SkillSearchResult, SkillsShView,
};
use hyprlayer_core::skill_sources::{
    SkillInstallPreview, SkillInstallReport, SkillLockStatus, SkillRestoreReport, SkillSourceInput,
    SkillUpdate, SkillfishCandidate,
};
use hyprlayer_core::skills::{AgentSkill, SkillAssetText, SkillFile, SlashCommand};
use hyprlayer_core::worktree::seed::SeedReport;
use hyprlayer_core::worktree::{PullOutcome, WorktreeStatus};
use hyprlayer_core::{
    Harness, LogCursor, ProjectSource, ScriptKind, Session, SessionLogEntry, Stage, Workstream,
    WorkstreamDoc, WorktreeMode,
};
use hyprlayer_models::{
    AgentSignal, AgentStatusReport, AgentWhoami, ArchiveReport, ChildWorkstream,
    ClaudeWorktreeAnswer, ClaudeWorktreeEvent, ContextBreakdown, HostStats, LeadCodexSignIn,
    LeadHandoverUpdate, LeadMemoryRequest, LeadMessage, LeadMessageDraft, LeadMessageReceipt,
    LeadPeer, LeadQueueItem, LeadReview, LeadReviewDecision, LeadSend, LeadThread, LeadThreadBrief,
    LeadView, LeadWriteScope, MergeApproval, MergeJoinPreview, MergeLine, MergePlace,
    MessageDelivery, PendingPrompt, PermissionDecision, PromptAnswer, PtyAgent, PtyControlOutcome,
    RevealTarget, ScreenPrompt, ScriptRuntime, SessionContext, SessionRev, SessionTurns,
    SpawnPtyAgentRequest, SpawnSessionRequest, SpawnedAgent, TerminalTheme, WaitOutcome, WaitUntil,
    Wake, WakeCondition,
};
use hyprlayer_proto::WireError;
use serde::{Deserialize, Serialize};

use crate::client::RpcClient;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkstreamView {
    pub item: Workstream,
    pub git: WorktreeStatus,
    pub seed: Option<SeedReport>,
    /// Why the setup script of a workstream a Lead created was refused, for the Lead to act on.
    #[serde(default)]
    pub setup_refused: Option<ScriptRefusal>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptRefusal {
    pub message: String,
    pub remedy: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchivedWorkstreamView {
    pub item: Workstream,
    pub archive_path: String,
    pub archive_exists: bool,
    pub info: ArchiveInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedBranchPrefixes {
    pub prefixes: Vec<BranchPrefix>,
    pub default_prefix: String,
    pub repo: Vec<BranchPrefix>,
    pub source: PrefixSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptContext {
    pub branch: String,
    pub base_branch: String,
    pub changed_files: String,
    pub diff: String,
    pub last_commit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeFile {
    pub content: String,
    pub mtime_ms: f64,
}

/// `CreateProjectResult` with its `CoreError` lowered to the wire envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatedProject {
    pub project: ProjectView,
    pub github_url: Option<String>,
    pub github_error: Option<WireError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnouncedClient {
    pub features: Vec<String>,
}

/// An owner's GitHub avatar. `data` is base64: a JSON number array costs 3.6x
/// on the wire, and the format travels with it because GitHub serves an
/// uploaded photo as JPEG and a generated identicon as PNG.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoAvatar {
    pub format: AvatarFormat,
    pub data: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "status",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum SessionImage {
    Found {
        format: ImageFormat,
        data: String,
        width: u32,
        height: u32,
    },
    Missing,
    TooLarge {
        bytes: u64,
    },
    Unsupported,
    Unreferenced,
}

/// A session a client views and the rev it last applied.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchedSession {
    pub session_id: String,
    pub rev: u64,
}

hyprlayer_proto::commands! {
    client = RpcClient;

    GetBootstrap: get_bootstrap() -> BootstrapResult;
    GetProject: get_project(path: String) -> Option<ProjectInspection>;
    InspectRepoPath: inspect_repo_path(path: String) -> RepoPathStatus;
    ImportProject: import_project(path: String, branch: Option<String>, directory_name: Option<String>, thoughts_dir: Option<String>, profile: Option<String>, bootstrap_user: Option<String>) -> ProjectView;
    ImportLocalFolder: import_local_folder(path: String, directory_name: Option<String>) -> ProjectView;
    CloneProject: clone_project(url: String, location: Option<String>, name: Option<String>, thoughts_dir: Option<String>, profile: Option<String>, bootstrap_user: Option<String>) -> ProjectView;
    CreateProject: create_project(req: CreateProjectRequest) -> CreatedProject;
    CancelProjectAdd: cancel_project_add() -> bool;
    ListGithubOwners: list_github_owners() -> GithubOwnersOutcome;
    PublishProjectToGithub: publish_project_to_github(op_id: String, path: String, owner: String, name: String, is_private: bool) -> String;
    RemoveProject: remove_project(path: String, delete_files: bool) -> ();
    ReorderProjects: reorder_projects(paths: Vec<String>) -> ();
    ListRecentRepos: list_recent_repos() -> Vec<GithubRepo>;
    ListThoughtsProfiles: list_thoughts_profiles() -> Vec<ThoughtsProfile>;
    CreateThoughtsProfile: create_thoughts_profile(name: String, thoughts_repo: Option<String>) -> ThoughtsProfile;
    SyncThoughts: sync_thoughts(path: String, message: Option<String>) -> SyncThoughtsResult;
    RunBackendHealth: run_backend_health(path: String) -> BackendHealth;
    GetWorktreeFiles: get_worktree_files(path: String) -> Vec<String>;
    SetWorktreeFiles: set_worktree_files(path: String, patterns: Vec<String>) -> Vec<String>;
    CheckWorktreeFiles: check_worktree_files(path: String) -> SeedReport;
    BrowseDirectory: browse_directory(path: Option<String>) -> DirListing;
    FindProject: find_project(path: String) -> Option<ProjectView>;
    ProjectSourceOf: project_source_of(path: String) -> ProjectSource;
    GetRepoAvatar: get_repo_avatar(owner: String, size: u32) -> Option<RepoAvatar>;
    SetProjectIcon: set_project_icon(path: String, icon: ProjectIcon) -> ProjectView;
    UploadProjectIcon: upload_project_icon(path: String, data: String, expected: ProjectIcon) -> ProjectIcon;
    GetProjectIconImage: get_project_icon_image(path: String) -> Option<RepoAvatar>;
    GetReleaseNotes: get_release_notes() -> Vec<ReleaseNotes>;

    QueryDocs: query_docs(query: ThoughtQuery) -> QueryResult;
    CountDocs: count_docs(project: Option<String>, filters: Option<ThoughtQuery>) -> DocCounts;
    MarkDocRead: mark_doc_read(id: String) -> ();
    MarkDocUnread: mark_doc_unread(id: String) -> ();
    GetDoc: get_doc(id: String) -> Document;
    SaveDoc: save_doc(id: String, content: String, base_mtime_ms: f64) -> DocMeta;
    PatchDocFrontmatter: patch_doc_frontmatter(id: String, patch: FmPatch, base_mtime_ms: f64) -> DocMeta;
    SaveDocParts: save_doc_parts(id: String, body: String, frontmatter: FrontmatterEdit, base_mtime_ms: f64) -> DocMeta;
    ResolveRelatedDocs: resolve_related_docs(id: String, values: Vec<String>) -> Vec<RelatedLink>;
    CreateDoc: create_doc(input: CreateDocumentRequest) -> DocMeta;
    ResolveDocPath: resolve_doc_path(id: String) -> String;
    DocWebUrl: doc_web_url(id: String) -> Option<String>;
    GetThoughtsGitStatus: get_thoughts_git_status(project_path: String) -> ThoughtsRepoStatus;

    ListWorkstreams: list_workstreams(project_path: String, include_archived: bool) -> Vec<WorkstreamView>;
    ListAllWorkstreams: list_all_workstreams() -> Vec<WorkstreamView>;
    ListWorkstreamBases: list_workstream_bases(project_path: String) -> WorkstreamBases;
    FetchProjectRemote: fetch_project_remote(project_path: String) -> ();
    DiscardProjectChanges: discard_project_changes(project_path: String) -> u32;
    CreateWorkstream: create_workstream(project_path: String, title: String, base: Option<String>, mode: WorktreeMode, branch: Option<String>, branch_prefix: Option<String>) -> WorkstreamView;
    GetBranchPrefixes: get_branch_prefixes(project_path: String) -> ResolvedBranchPrefixes;
    SetBranchPrefixes: set_branch_prefixes(project_path: String, prefixes: Vec<BranchPrefix>) -> Vec<BranchPrefix>;
    RenameWorkstream: rename_workstream(id: String, title: String) -> ();
    PreviewBranchRename: preview_branch_rename(id: String, title: String) -> Option<BranchRename>;
    RenameWorkstreamBranch: rename_workstream_branch(id: String, title: String) -> ();
    SetWorkstreamBaseBranch: set_workstream_base_branch(id: String, base: String) -> ();
    UpdateWorkstreamFromBase: update_workstream_from_base(id: String) -> PullOutcome;
    PullWorkstreamBranch: pull_workstream_branch(id: String) -> PullOutcome;
    FetchWorkstreamRemote: fetch_workstream_remote(id: String) -> ();
    SetWorkstreamStage: set_workstream_stage(id: String, stage: Stage) -> ();
    AttachWorkstreamDoc: attach_workstream_doc(id: String, doc_path: String, role: String) -> Vec<WorkstreamDoc>;
    ListWorkstreamDocs: list_workstream_docs(id: String) -> Vec<WorkstreamDoc>;
    ListProjectMemory: list_project_memory(id: String) -> ProjectMemory;
    SaveProjectMemoryFile: save_project_memory_file(id: String, name: String, content: String, base_mtime_ms: f64) -> ();
    ArchiveWorkstream: archive_workstream(id: String, skip_scripts: bool) -> ();
    ListChildWorkstreams: list_child_workstreams(id: String) -> Vec<ChildWorkstream>;
    ListArchivedWorkstreams: list_archived_workstreams() -> Vec<ArchivedWorkstreamView>;
    RestoreWorkstream: restore_workstream(id: String, target: Option<String>) -> WorkstreamView;
    DeleteArchivedWorkstream: delete_archived_workstream(id: String) -> ();
    RefreshArchivedWorkstreams: refresh_archived_workstreams() -> u32;
    KeepArchivedWorkstream: keep_archived_workstream(id: String) -> ();
    PurgeArchivedWorkstreams: purge_archived_workstreams(ids: Vec<String>) -> ArchiveCleanupReport;
    ReprovisionWorkstream: reprovision_workstream(id: String) -> WorkstreamView;
    WorktreeGitStatus: worktree_git_status(id: String) -> WorktreeGitStatus;
    WorkstreamPromptContext: workstream_prompt_context(id: String) -> PromptContext;
    WorktreeStage: worktree_stage(id: String, paths: Vec<String>) -> ();
    WorktreeUnstage: worktree_unstage(id: String, paths: Vec<String>) -> ();
    WorktreeDiscard: worktree_discard(id: String, paths: Vec<String>) -> ();
    WorktreeFileSides: worktree_file_sides(id: String, path: String, staged: bool) -> FileSides;
    ReviewChangedFiles: review_changed_files(workstream_id: String) -> ReviewFileList;
    ReviewFileSides: review_file_sides(workstream_id: String, path: String) -> ReviewFileSides;
    GetReview: get_review(workstream_id: String) -> ReviewView;
    SummarizeValidationReport: summarize_validation_report(report: String) -> Option<ValidationSummary>;
    SetReviewFileViewed: set_review_file_viewed(req: SetReviewFileViewedRequest) -> ();
    AddReviewComment: add_review_comment(req: AddReviewCommentRequest) -> ReviewComment;
    EditReviewComment: edit_review_comment(workstream_id: String, comment_id: String, body: String) -> ();
    DeleteReviewComment: delete_review_comment(workstream_id: String, comment_id: String) -> ();
    ResolveReviewComment: resolve_review_comment(workstream_id: String, comment_id: String, resolved: bool) -> ();
    ResolveReviewNote: resolve_review_note(workstream_id: String, note_id: String, resolved: bool) -> ();
    SubmitReview: submit_review(req: SubmitReviewRequest) -> SubmitReviewResult;
    MarkReviewRoundDelivered: mark_review_round_delivered(workstream_id: String, round: u32) -> ();
    StartGoal: start_goal(request: StartGoalRequest) -> Goal;
    PauseGoal: pause_goal(goal_id: String) -> Goal;
    ResumeGoal: resume_goal(goal_id: String) -> Goal;
    StopGoal: stop_goal(goal_id: String) -> Goal;
    UpdateGoal: update_goal(goal_id: String, patch: GoalPatch) -> Goal;
    GetGoal: get_goal(goal_id: String) -> GoalDetail;
    ListGoals: list_goals(workstream_id: Option<String>, active_only: bool) -> Vec<Goal>;
    DeriveGoal: derive_goal(request: DeriveGoalRequest) -> GoalSpec;
    WorktreeListDir: worktree_list_dir(id: String, path: String) -> Vec<DirEntry>;
    WorktreeReadFile: worktree_read_file(id: String, path: String) -> WorktreeFile;
    WorktreeWriteFile: worktree_write_file(id: String, path: String, content: String, base_mtime_ms: f64) -> f64;
    ListSlashCommands: list_slash_commands(id: String) -> Vec<SlashCommand>;
    WorktreeSearchFiles: worktree_search_files(id: String, query: String, limit: u32) -> Vec<String>;
    ListWorkstreamCommits: list_workstream_commits(id: String) -> Vec<CommitEntry>;
    WorktreeCommitFiles: worktree_commit_files(id: String, sha: String) -> Vec<GitFileEntry>;
    WorktreeCommitFileSides: worktree_commit_file_sides(id: String, sha: String, path: String) -> FileSides;
    WatchWorktree: watch_worktree(workstream_id: Option<String>) -> ();
    WorkstreamPrStatus: workstream_pr_status(id: String) -> PrLookup;
    ListWorkstreamOpenPrs: list_workstream_open_prs(id: String, query: String) -> Vec<PrSummary>;
    PreviewWorkstreamPr: preview_workstream_pr(id: String, pr_number: u32) -> Option<PrSummary>;
    AttachWorkstreamPr: attach_workstream_pr(id: String, pr_number: u32) -> Option<PrStatus>;
    DetachWorkstreamPr: detach_workstream_pr(id: String) -> ();
    MergeWorkstreamPr: merge_workstream_pr(id: String, method: MergeMethod) -> ();

    ListMergeLines: list_merge_lines(project_path: String) -> Vec<MergeLine>;
    PreviewMergeJoin: preview_merge_join(workstream_id: String) -> MergeJoinPreview;
    GetMergeMethod: get_merge_method(project_path: String) -> MergeMethod;
    SetMergeMethod: set_merge_method(project_path: String, method: MergeMethod) -> ();
    JoinMergeLine: join_merge_line(workstream_id: String, place: MergePlace, method: Option<MergeMethod>) -> MergeLine;
    MoveMergeEntry: move_merge_entry(workstream_id: String, place: MergePlace) -> MergeLine;
    TakeOutMergeEntry: take_out_merge_entry(workstream_id: String) -> MergeLine;
    ApproveMergeGroup: approve_merge_group(project_path: String, target: String, approval: MergeApproval) -> MergeLine;
    ResumeMergeLine: resume_merge_line(project_path: String, target: String, approval: Option<MergeApproval>) -> MergeLine;
    ResumeMergeLineForLead: resume_merge_line_for_lead(project_path: String, target: String) -> MergeLine;

    SendUserMessage: send_user_message(session_id: String, text: String, attached_docs: Vec<String>, prompt_name: Option<String>, client_message_id: Option<String>, base_rev: Option<u64>) -> ();
    SendChatMessage: send_chat_message(session_id: String, text: String, attached_docs: Vec<String>, prompt_name: Option<String>, client_message_id: Option<String>, base_rev: Option<u64>) -> Option<String>;
    SendMessageNow: send_message_now(session_id: String, text: String, attached_docs: Vec<String>, prompt_name: Option<String>, client_message_id: Option<String>, base_rev: Option<u64>) -> Option<String>;
    SendQueuedNow: send_queued_now(session_id: String) -> ();
    RespondPermission: respond_permission(session_id: String, request_id: String, allow: bool, message: Option<String>) -> ();
    AnswerQuestion: answer_question(session_id: String, request_id: String, answers: QuestionAnswers) -> ();
    InterruptSession: interrupt_session(session_id: String) -> ();
    CancelQueuedMessage: cancel_queued_message(session_id: String, client_message_id: String) -> bool;
    KillSession: kill_session(session_id: String) -> ();
    ForceStopSession: force_stop_session(session_id: String) -> ();
    WithdrawSessionRelays: withdraw_session_relays(session_id: String) -> ();
    SetSessionModel: set_session_model(session_id: String, model: Option<String>) -> ();
    SetSessionEffort: set_session_effort(session_id: String, effort: Option<String>) -> ();
    SetSessionHarness: set_session_harness(session_id: String, harness: Harness, model: Option<String>, effort: Option<String>) -> ();
    SetSessionPermissionMode: set_session_permission_mode(session_id: String, mode: Option<PermissionMode>) -> ();
    ListSessions: list_sessions(workstream_id: String) -> Vec<Session>;
    GetSessionLog: get_session_log(session_id: String) -> Vec<SessionLogEntry>;
    ListSessionTurns: list_session_turns(session_id: String, cursor: LogCursor, limit: u32) -> SessionTurns;
    GetSessionContext: get_session_context(session_id: String) -> Option<SessionContext>;
    GetSessionContextBreakdown: get_session_context_breakdown(session_id: String) -> Option<ContextBreakdown>;
    RefreshSessionContext: refresh_session_context(session_id: String) -> ();
    AnnounceClient: announce_client(client_id: String, device: String, capabilities: Vec<String>) -> AnnouncedClient;
    WatchSessions: watch_sessions(sessions: Vec<WatchedSession>) -> Vec<SessionRev>;
    ListActiveSessions: list_active_sessions() -> Vec<ActiveSession>;
    SetSessionTitle: set_session_title(session_id: String, title: Option<String>) -> ();
    RecapSession: recap_session(session_id: String) -> Option<String>;
    SetSessionArchived: set_session_archived(session_id: String, archived: bool) -> ();
    DeleteSession: delete_session(session_id: String) -> ();
    LaunchAndConverse: launch_and_converse(session_id: String) -> ();
    ListLeads: list_leads() -> Vec<LeadView>;
    MessageLead: message_lead(project_path: String, text: String) -> String;
    SetLeadHarness: set_lead_harness(project_path: String, harness: Option<Harness>) -> LeadView;
    LeadWriteScope: lead_write_scope() -> LeadWriteScope;
    LeadMemory: lead_memory(request: LeadMemoryRequest) -> serde_json::Value;
    CommitWorkstream: commit_workstream(workstream_id: String, message: String, paths: Vec<String>) -> String;
    SetLeadRemoteControl: set_lead_remote_control(project_path: String, enabled: bool) -> LeadView;
    RestartLead: restart_lead(project_path: String) -> bool;
    ClearLead: clear_lead(session_id: String) -> ();
    SendToLead: send_to_lead(project_path: String, send: LeadSend) -> String;
    ListLeadQueue: list_lead_queue(project_path: String) -> Vec<LeadQueueItem>;
    AddLeadQueueItem: add_lead_queue_item(project_path: String, title: String, summary: String) -> LeadQueueItem;
    StartLeadQueueItem: start_lead_queue_item(project_path: String, id: String, workstream_id: String) -> LeadQueueItem;
    FinishLeadQueueItem: finish_lead_queue_item(project_path: String, id: String) -> LeadQueueItem;
    RemoveLeadQueueItem: remove_lead_queue_item(project_path: String, id: String) -> ();
    ReorderLeadQueue: reorder_lead_queue(project_path: String, ids: Vec<String>) -> ();
    ListPeerLeads: list_peer_leads() -> Vec<LeadPeer>;
    ReadLeadThread: read_lead_thread(thread_id: String) -> LeadThread;
    SendLeadMessage: send_lead_message(draft: LeadMessageDraft) -> LeadMessageReceipt;
    UpdateLeadHandover: update_lead_handover(id: String, update: LeadHandoverUpdate, reason: Option<String>) -> LeadMessage;
    ListLeadReviews: list_lead_reviews() -> Vec<LeadReview>;
    DecideLeadReview: decide_lead_review(message_id: String, decision: LeadReviewDecision, note: Option<String>) -> LeadMessage;
    ListLeadThreads: list_lead_threads(project_path: String) -> Vec<LeadThreadBrief>;
    GetLeadThread: get_lead_thread(thread_id: String) -> LeadThread;
    AllowLeadThread: allow_lead_thread(thread_id: String, allowed: bool) -> LeadThreadBrief;
    ClearLeadThread: clear_lead_thread(thread_id: String, up_to_seq: i64) -> ();
    HostStats: host_stats() -> HostStats;
    SetWatchOpen: set_watch_open(stream_id: u64, open: bool) -> ();

    ImportAttachment: import_attachment(workstream_id: String, src_path: String) -> String;
    // Attachment bytes are base64: a JSON number array costs 3.6x on the wire.
    SaveAttachment: save_attachment(workstream_id: String, file_name: String, data: String) -> String;
    ReadAttachment: read_attachment(path: String) -> String;
    ReadSessionImage: read_session_image(session_id: String, path: String, fit: Option<ImageFit>) -> SessionImage;
    ReadToolImage: read_tool_image(session_id: String, tool_use_id: String, path: Option<String>, fit: Option<ImageFit>) -> SessionImage;

    SetBinaryOverride: set_binary_override(kind: BinaryKind, path: Option<String>) -> Vec<BinaryStatus>;
    RedetectBinaries: redetect_binaries() -> Vec<BinaryStatus>;
    DetectCliInstallMethods: detect_cli_install_methods() -> Vec<CliInstallMethod>;
    HyprlayerCliUpdateCheck: hyprlayer_cli_update_check() -> CliUpdateCheck;
    UpdateHyprlayerCli: update_hyprlayer_cli() -> CliUpdateResult;
    AutoUpdateHyprlayerCli: auto_update_hyprlayer_cli(app_version: String) -> CliAutoUpdateOutcome;
    InstallHyprlayerCli: install_hyprlayer_cli(method: CliInstallMethodId) -> ();
    DetectToolInstallMethods: detect_tool_install_methods() -> Vec<ToolInstallMethods>;
    InstallTool: install_tool(kind: BinaryKind, method: CliInstallMethodId) -> BinaryStatus;
    GetAppSettings: get_app_settings() -> AppSettings;
    SetAppSettings: set_app_settings(settings: AppSettings) -> AppSettings;
    GithubUsername: github_username() -> Option<String>;
    DefaultUsername: default_username() -> String;
    ClaudeSyncModels: claude_sync_models(add: Vec<String>, seen: Vec<String>) -> AppSettings;
    SetQuitConfirm: set_quit_confirm(confirm: bool) -> ();
    DefaultShellName: default_shell_name() -> String;
    WorktreeRoot: worktree_root() -> String;
    SetForeground: set_foreground(foreground: bool) -> ();
    SetEnvOverlay: set_env_overlay(vars: BTreeMap<String, String>) -> ();

    AccountStatus: account_status() -> AccountStatus;
    AccountStartSignIn: account_start_sign_in(port: u16) -> SignInStart;
    AccountFinishSignIn: account_finish_sign_in(state: String, code: String) -> AccountStatus;
    AccountSignOut: account_sign_out() -> AccountStatus;

    OpencodeCatalog: opencode_catalog(force: bool) -> OpencodeCatalog;
    OpencodeAuthList: opencode_auth_list() -> Vec<OpencodeAuthEntry>;
    OpencodeSetProviderKey: opencode_set_provider_key(provider: String, key: String) -> Vec<OpencodeAuthEntry>;
    OpencodeRemoveProvider: opencode_remove_provider(provider: String) -> Vec<OpencodeAuthEntry>;
    OpencodeSignInMethods: opencode_sign_in_methods() -> Vec<OpencodeSignInMethod>;
    OpencodeBeginSignIn: opencode_begin_sign_in(provider: String, method_id: String) -> OpencodeSignInAttempt;
    OpencodeSignInStatus: opencode_sign_in_status(provider: String, attempt_id: String) -> OpencodeSignInStatus;
    OpencodeCompleteSignIn: opencode_complete_sign_in(provider: String, attempt_id: String, code: String) -> OpencodeSignInStatus;
    OpencodeCancelSignIn: opencode_cancel_sign_in(provider: String, attempt_id: String) -> ();
    SetOpencodeDefaultModel: set_opencode_default_model(model: Option<String>) -> ();
    InstallOpencode: install_opencode() -> ();
    ClaudeAuthStatus: claude_auth_status() -> ClaudeAuthStatus;
    ClaudeProbe: claude_probe() -> ClaudeProbe;
    CodexProbe: codex_probe() -> CodexProbe;
    AntigravityProbe: antigravity_probe() -> AntigravityProbe;
    CodexLoginWithApiKey: codex_login_with_api_key(api_key: String) -> CodexProbe;
    CodexLogout: codex_logout() -> CodexProbe;
    GetLeadCodexSignIn: get_lead_codex_sign_in(session_id: String) -> LeadCodexSignIn;
    OllamaStatus: ollama_status() -> OllamaStatus;
    OllamaSetEndpoint: ollama_set_endpoint(endpoint: Option<String>) -> OllamaStatus;
    OllamaSetSelectedModels: ollama_set_selected_models(models: Vec<String>) -> ();
    OllamaSetDefaultModel: ollama_set_default_model(model: Option<String>) -> ();
    GenerateTitleClaude: generate_title_claude(flag: String, prompt: String) -> String;
    GenerateTitleOpencode: generate_title_opencode(model: String, prompt: String) -> String;
    GenerateTitleCodex: generate_title_codex(model: String, prompt: String) -> String;

    TerminalWrite: terminal_write(terminal_id: String, data: String) -> ();
    TerminalResize: terminal_resize(terminal_id: String, cols: u16, rows: u16) -> ();
    TerminalFocus: terminal_focus(terminal_id: String) -> ();
    TerminalTakeSize: terminal_take_size(terminal_id: String) -> ();
    TerminalTheme: terminal_theme(theme: TerminalTheme) -> ();
    TerminalFrameAck: terminal_frame_ack(stream_id: u64, seq: u64) -> ();
    TerminalClose: terminal_close(terminal_id: String) -> ();
    AgentResize: agent_resize(terminal_id: String, cols: u16, rows: u16) -> ();
    CaptureAgentSession: capture_agent_session(workstream_id: String, engine_id: String, after_ms: f64, exclude: Vec<String>) -> Option<String>;
    MintCodexSession: mint_codex_session(workstream_id: String, command: String) -> Option<String>;
    AgentSessionExists: agent_session_exists(workstream_id: String, engine_id: String, session_id: String) -> bool;
    ReportAgentSignal: report_agent_signal(token: String, signal: AgentSignal) -> ();
    ReportAgentStatus: report_agent_status(token: String, report: AgentStatusReport) -> ();
    ModelSwitchPending: model_switch_pending(token: String) -> bool;
    HoldAgentPermission: hold_agent_permission(token: String, signal: AgentSignal, input: serde_json::Value) -> Option<PermissionDecision>;
    ClaudeWorktree: claude_worktree(token: String, event: ClaudeWorktreeEvent) -> ClaudeWorktreeAnswer;
    PtyAgentSetModel: pty_agent_set_model(terminal_id: String, model: String) -> PtyControlOutcome;
    PtyAgentSetEffort: pty_agent_set_effort(terminal_id: String, effort: String) -> ();
    PtyAgentSetPermissionMode: pty_agent_set_permission_mode(terminal_id: String, mode: String) -> ();
    ListPtyAgents: list_pty_agents(workstream_id: Option<String>) -> Vec<PtyAgent>;
    ListStoppedPtyAgents: list_stopped_pty_agents() -> Vec<PtyAgent>;
    RestartPtyAgent: restart_pty_agent(terminal_id: String) -> ();
    ShutdownWhenIdle: shutdown_when_idle() -> bool;
    AnnounceAgent: announce_agent(token: String) -> AgentWhoami;
    NotifyUser: notify_user(title: String, body: String) -> ();
    RequestAttention: request_attention(reason: String) -> ();
    SpawnSession: spawn_session(request: SpawnSessionRequest) -> Session;
    SpawnAgent: spawn_agent(request: SpawnSessionRequest) -> SpawnedAgent;
    WaitSession: wait_session(session_id: String, until: WaitUntil, timeout_ms: u32) -> WaitOutcome;
    SendAgentMessage: send_agent_message(session_id: String, text: String, interrupt: bool) -> MessageDelivery;
    SpawnPtyAgent: spawn_pty_agent(request: SpawnPtyAgentRequest) -> PtyAgent;
    SendPtyMessage: send_pty_message(terminal_id: String, text: String, interrupt: bool) -> MessageDelivery;
    ReadTerminal: read_terminal(terminal_id: String, lines: u32) -> String;
    ReadSessionPrompts: read_session_prompts(session_id: String) -> Vec<PendingPrompt>;
    ReadPtyPrompt: read_pty_prompt(terminal_id: String) -> ScreenPrompt;
    AnswerPrompt: answer_prompt(answer: PromptAnswer) -> ();
    WaitPtyAgent: wait_pty_agent(terminal_id: String, until: WaitUntil, timeout_ms: u32) -> WaitOutcome;
    InterruptPtyAgent: interrupt_pty_agent(terminal_id: String) -> ();
    KillPtyAgent: kill_pty_agent(terminal_id: String) -> ();
    SetPtyAgentTitle: set_pty_agent_title(terminal_id: String, title: String) -> ();
    ArchiveWorkstreamForAgent: archive_workstream_for_agent(workstream_id: String, include_children: bool) -> ArchiveReport;
    RequestReveal: request_reveal(target: RevealTarget) -> ();
    WakeWhen: wake_when(condition: WakeCondition, timeout_ms: Option<u32>) -> Wake;
    ListWakes: list_wakes() -> Vec<Wake>;
    CancelWake: cancel_wake(wake_id: String) -> ();

    GetScripts: get_scripts(project_path: String) -> ScriptSettings;
    SetScripts: set_scripts(project_path: String, scripts: ScriptSettings) -> ();
    ScriptStart: script_start(workstream_id: String, kind: ScriptKind) -> ();
    ScriptStop: script_stop(workstream_id: String) -> ();
    GetScriptRuntime: get_script_runtime(workstream_id: String) -> ScriptRuntime;
    ListRunningScripts: list_running_scripts() -> Vec<String>;
    GetScriptOutput: get_script_output(workstream_id: String, kind: ScriptKind) -> Option<String>;
    ScriptClearOutput: script_clear_output(workstream_id: String, kind: ScriptKind, terminal_id: Option<String>) -> ();

    GetSetupStatus: get_setup_status() -> SetupStatus;
    ResolveAgentConflicts: resolve_agent_conflicts(replace: Vec<String>, keep: Vec<String>, backup: bool) -> ConflictResolution;
    ReplaceEditedAgents: replace_edited_agents(seen: Vec<String>) -> BundleInstall;
    ReinstallAgentsAnyway: reinstall_agents_anyway() -> BundleInstall;
    CheckThoughtsLocation: check_thoughts_location(path: String) -> Option<FolderProblem>;
    GetAiStatus: get_ai_status() -> AiStatus;
    ProbeDefaultThoughts: probe_default_thoughts() -> ThoughtsProbe;
    InitThoughtsRepo: init_thoughts_repo(user: String, source: ThoughtsSource) -> BootstrapResult;

    PreviewPromptImport: preview_prompt_import(source: String, taken_chords: Vec<String>) -> PromptImportPreview;
    ApplyPromptImport: apply_prompt_import(decision: PromptImportDecision) -> PromptImportResult;
    ExportPrompts: export_prompts(request: PromptExportRequest) -> PromptExportResult;

    ListAgentFiles: list_agent_files(project_path: Option<String>) -> Vec<AgentFile>;
    SaveAgentFile: save_agent_file(agent: AgentFile) -> AgentFile;
    DeleteAgentFile: delete_agent_file(path: String) -> ();
    NewAgentFilePath: new_agent_file_path(name: String, source: String, project_path: Option<String>) -> Option<String>;
    AgentContextFiles: agent_context_files(project_path: Option<String>) -> Vec<AgentContextFile>;
    AgentMcpServers: agent_mcp_servers(project_path: Option<String>) -> Vec<AgentMcpServer>;
    AgentSkills: agent_skills(project_path: Option<String>) -> Vec<AgentSkill>;
    ListSkillFiles: list_skill_files(project_path: Option<String>) -> Vec<SkillFile>;
    ReadSkillFile: read_skill_file(project_path: Option<String>, path: String) -> String;
    ReadSkillAsset: read_skill_asset(project_path: Option<String>, skill_path: String, rel_path: String) -> SkillAssetText;
    PreviewSkillInstall: preview_skill_install(project_path: Option<String>, source: SkillSourceInput) -> SkillInstallPreview;
    InstallSkill: install_skill(project_path: Option<String>, token: String, scope: SkillScope, targets: Vec<SkillTarget>) -> SkillInstallReport;
    RemoveSkill: remove_skill(project_path: Option<String>, scope: SkillScope, name: String) -> ();
    SearchSkillSource: search_skill_source(query: String) -> Vec<SkillSearchResult>;
    SkillLeaderboard: skill_leaderboard(view: SkillsShView, page: u32) -> SkillLeaderboardPage;
    SkillOwnerSearch: skill_owner_search(owner: String, query: String) -> Vec<SkillSearchResult>;
    ListSkillLocks: list_skill_locks(project_path: Option<String>) -> Vec<SkillLockStatus>;
    CheckSkillUpdates: check_skill_updates(project_path: Option<String>) -> Vec<SkillUpdate>;
    PreviewSkillUpdate: preview_skill_update(project_path: Option<String>, scope: SkillScope, name: String) -> SkillInstallPreview;
    RestoreSkills: restore_skills(project_path: Option<String>, scope: SkillScope) -> SkillRestoreReport;
    ListSkillfishCandidates: list_skillfish_candidates(project_path: Option<String>) -> Vec<SkillfishCandidate>;
    AgentHarnessCounts: agent_harness_counts() -> Vec<HarnessCounts>;
    ExportAgentFile: export_agent_file(agent: AgentFile, overlay: AgentOverlay) -> String;
    AgentBundleStatus: agent_bundle_status() -> BundleStatus;
    UpdateAgentBundle: update_agent_bundle() -> BundleReport;
    AgentBundleVersions: agent_bundle_versions() -> AiVersions;
    InstallAgentBundleVersion: install_agent_bundle_version(version: Option<String>) -> BundleInstall;
    RepairAgentBundle: repair_agent_bundle() -> BundleInstall;
}

impl Request {
    /// Answers that carry a file's or a transcript's contents and can run to megabytes. They
    /// take turns for their own slots, so no other call waits behind them.
    pub fn answers_in_bulk(&self) -> bool {
        matches!(
            self,
            Request::ReadAttachment { .. }
                | Request::ReadSessionImage { .. }
                | Request::ReadToolImage { .. }
                | Request::ListSessionTurns { .. }
                | Request::GetSessionLog { .. }
                | Request::GetDoc { .. }
                | Request::QueryDocs { .. }
                | Request::WorktreeReadFile { .. }
                | Request::WorktreeFileSides { .. }
                | Request::WorktreeCommitFileSides { .. }
                | Request::ReviewFileSides { .. }
                | Request::WorkstreamPromptContext { .. }
                | Request::ReadTerminal { .. }
                | Request::GetScriptOutput { .. }
                | Request::ReadSkillFile { .. }
                | Request::ReadSkillAsset { .. }
        )
    }

    /// Calls a closed admission gate lets through: they park, or only steer a terminal's
    /// view, so none starts work; `shutdown_when_idle` is what closes it.
    pub fn passes_admission(&self) -> bool {
        matches!(
            self,
            Request::WaitSession { .. }
                | Request::WaitPtyAgent { .. }
                | Request::TerminalResize { .. }
                | Request::TerminalFocus { .. }
                | Request::TerminalFrameAck { .. }
                | Request::ShutdownWhenIdle { .. }
        )
    }

    /// Calls that park for their timeout, or must not queue behind slow ones such as `gh`.
    /// Their answers are a few bytes, so they take no slot.
    pub fn takes_no_slot(&self) -> bool {
        matches!(
            self,
            Request::WaitSession { .. }
                | Request::WaitPtyAgent { .. }
                | Request::TerminalWrite { .. }
                | Request::TerminalResize { .. }
                | Request::TerminalFocus { .. }
                | Request::TerminalFrameAck { .. }
                | Request::AutoUpdateHyprlayerCli { .. }
        )
    }
}
