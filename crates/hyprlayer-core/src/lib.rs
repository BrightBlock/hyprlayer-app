//! The Hyprlayer runtime library.
//!
//! # Supported API
//!
//! The supported surface is the [`HyprlayerRuntime`] facade and nothing else:
//! construct it with [`RuntimeOptions`] over an explicit [`RuntimeEnvironment`]
//! and [`RuntimePaths`], drive it through the fifteen service handles re-exported
//! below, observe [`RuntimeEvent`] through [`HyprlayerRuntime::subscribe`], and
//! stop it with [`HyprlayerRuntime::shutdown`]. Errors are [`CoreError`] and the
//! crate's [`Result`] alias; durable values are [`models`].
//!
//! Each service's operational request/result types live beside it, in its
//! `runtime::<service>` module, and are supported along with the handle:
//! [`runtime::settings_service`], [`runtime::providers`], [`runtime::sessions`],
//! [`runtime::projects`], [`runtime::library`], [`runtime::agents`],
//! [`runtime::prompts`], [`runtime::workstreams`], [`runtime::attachments`],
//! [`runtime::terminals`], [`runtime::scripts`], [`runtime::reviews`],
//! [`runtime::skills`], [`runtime::account`], [`runtime::goals`].
//!
//! `docs/architecture/rust-runtime-library.md` is the consumer-facing guide.
//!
//! # Not supported API
//!
//! Every other `pub mod` below is implementation detail with no stability
//! promise — provider protocols, raw stores, concrete registries, watchers,
//! Git/process implementations, and driver internals. They are public only
//! because `hyprlayer-app` still reaches through them for the desktop carve-outs
//! ADR-0008 names; that is a migration aid, not a contract. Renamed fields and
//! inherent methods may change under any of them without notice.

pub mod account;
pub mod agent;
pub mod agent_bundle;
pub mod agent_helpers;
pub mod agent_protections;
pub mod agents;
pub mod antigravity;
pub mod branch_prefix;
pub mod capability;
pub mod chat_agent;
pub mod claude;
pub mod codex;
pub mod config;
pub mod contract;
pub mod docs;
pub mod env;
pub mod error;
pub mod gitops;
pub mod host_stats;
pub mod hyprcli;
pub mod index;
pub mod lead;
pub mod mcp_tools;
pub mod merge_line;
pub mod omarchy;
pub mod opencode;
pub mod pipeline;
pub mod powershell;
pub mod pr;
pub mod process;
pub mod redact;
pub mod repo_settings;
pub mod repos;
pub mod review;
pub mod runtime;
pub mod scripts;
pub mod settings;
pub mod shell;
pub mod skill_sources;
pub mod skills;
pub mod slash;
pub mod storage_path;
pub mod store;
pub mod system;
pub mod task_list;
pub mod terminal;
pub mod thoughts_repo;
pub mod thoughts_sync;
pub(crate) mod tls;
pub mod tool_actions;
pub mod watch;
pub mod worktree;

pub use error::{CoreError, Result};
pub use hyprlayer_models as models;

pub use env::{RuntimeEnvironment, RuntimePaths};
pub use models::{
    Harness, LogCursor, PermissionMode, ProjectRecord, ProjectSource, RuntimeEvent, ScriptKind,
    Session, SessionEvent, SessionLogEntry, SessionState, Stage, Workstream, WorkstreamDoc,
    WorkstreamStatus, WorktreeMode,
};
pub use runtime::shutdown::ShutdownReport;
pub use runtime::{HyprlayerRuntime, RuntimeOptions};

pub use runtime::account::AccountService;
pub use runtime::agent_control::pty_controls::PtyControlService;
pub use runtime::agent_control::{AgentControlEndpoint, AgentControlService};
pub use runtime::agents::AgentService;
pub use runtime::attachments::AttachmentService;
pub use runtime::avatars::AvatarService;
pub use runtime::goals::GoalService;
pub use runtime::library::LibraryService;
pub use runtime::merge_line::MergeLineService;
pub use runtime::projects::ProjectService;
pub use runtime::prompts::PromptService;
pub use runtime::providers::ProviderService;
pub use runtime::reviews::ReviewService;
pub use runtime::scripts::ScriptService;
pub use runtime::sessions::SessionService;
pub use runtime::settings_service::SettingsService;
pub use runtime::setup::SetupService;
pub use runtime::skills::SkillService;
pub use runtime::terminals::TerminalService;
pub use runtime::watch::WatchService;
pub use runtime::workstreams::WorkstreamService;
