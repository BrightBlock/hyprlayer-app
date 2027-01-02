//! Wire contracts between `hyprlayer-server` and its clients (ADR-0009).
//!
//! `serde` is the only normal dependency; the desktop keeps its own `AppError`
//! and converts.

pub mod commands;
pub mod frame;

use serde::{Deserialize, Serialize};

/// Strict equality on the handshake: the frame format and envelope, not the
/// command table. A client needing a newer server raises its minimum server
/// version instead (ADR-0009).
pub const PROTOCOL_VERSION: u32 = 1;

/// A hello feature: part frames, stream credit and event gaps. A side uses them only once its peer announced it.
pub const FLOW_CONTROL: &str = "flow_control";

/// A hello feature: terminal output as raw bytes in its stream frame (`frame::TAG_TERMINAL_OUTPUT`), not base64 in JSON.
pub const RAW_TERMINAL: &str = "raw_terminal";

/// A hello feature: the client reports what it has read (`received`), and the server keeps no more unread on the link than its measured rate and round trip need.
pub const LINK_CREDIT: &str = "link_credit";

/// A hello feature: the peer answers `ping` with `pong`, so a link gone silent can be given up.
pub const HEARTBEAT: &str = "heartbeat";

/// A hello feature: the client renders a terminal at the size its stream gives (`resized`), so
/// only the active client's fit sizes a shared terminal.
pub const TERMINAL_SIZE: &str = "terminal_size";

/// A hello feature: the client renders the server's screen of a terminal, so the server answers
/// the program's queries for it. A server that lists it takes `terminal_theme`.
pub const SCREEN_FRAMES: &str = "screen_frames";

/// A hello feature: a shared terminal's size has one owner, which typing doesn't move. A client
/// that lists it asks for the size with `terminal_take_size`; a server that lists it takes that,
/// and tells each frame stream's client whether it owns the size (`resized.owner`).
pub const SIZE_OWNER: &str = "size_owner";

/// A hello feature: the server fetches and caches GitHub owner avatars, and answers `get_repo_avatar`.
pub const REPO_AVATARS: &str = "repo_avatars";

/// A hello feature: the server takes `force_stop_session`, Stop's kill, which a person's stop mark leaves out.
pub const FORCE_STOP: &str = "force_stop";

/// A hello feature: the server reads the published changelog and answers `get_release_notes`.
pub const RELEASE_NOTES: &str = "release_notes";

/// A hello feature: the server takes `restart_pty_agent`, a PTY agent's Restart in place.
pub const PTY_RESTART: &str = "pty_restart";

/// A hello feature: the server takes `set_lead_harness`, the Lead's engine for one project.
pub const LEAD_HARNESS: &str = "lead_harness";

/// A hello feature: `set_lead_harness` takes `None`, which follows the global harness again.
pub const LEAD_HARNESS_DEFAULT: &str = "lead_harness_default";

/// A send can return the successor that received a Lead chat message.
pub const LEAD_CHAT_HANDOFF: &str = "lead_chat_handoff";

/// A hello feature: the server takes `withdraw_session_relays`, a closed child tab's withdrawal.
pub const WITHDRAW_RELAYS: &str = "withdraw_relays";

/// A hello feature: the server takes `shutdown_when_idle`, which stops it only if no agent is
/// in progress, read with no request admitted in between.
pub const IDLE_SHUTDOWN: &str = "idle_shutdown";

/// A hello feature: the server takes `restart_lead`, a person's Restart of a project's Lead.
pub const LEAD_RESTART: &str = "lead_restart";

pub const LEAD_CLEAR: &str = "lead_clear";

pub const SESSION_IMAGES: &str = "session_images";

pub const TOOL_IMAGES: &str = "tool_images";

pub const PROJECT_ICONS: &str = "project_icons";

pub const SEND_NOW: &str = "send_now";
pub const SEND_REPEATS: &str = "send_repeats";

pub const ANTIGRAVITY_HARNESS: &str = "antigravity_harness";
pub const ANTIGRAVITY_LEAD: &str = "antigravity_lead";
pub const SESSION_CONTEXT: &str = "session_context";
pub const LEAD_THREADS: &str = "lead_threads";
pub const LEAD_THREAD_CLEAR: &str = "lead_thread_clear";
pub const TOOL_INSTALL: &str = "tool_install";
pub const SETUP_STATUS: &str = "setup_status";
pub const LEAD_CODEX_SIGN_IN: &str = "lead_codex_sign_in";
pub const CLI_AUTO_UPDATE: &str = "cli_auto_update";
pub const MERGE_LINE: &str = "merge_line";
pub const SKILLS_SH_FILTERS: &str = "skills_sh_filters";
pub const ASK_NOTICES: &str = "ask_notices";
pub const ARCHIVE_ON_MERGE: &str = "archive_on_merge";
pub const HELPER_AGENT_SETTINGS: &str = "helper_agent_settings";
pub const CHAT_AGENT: &str = "chat_agent";
pub const AGENT_PROTECTIONS: &str = "agent_protections";
pub const CANCEL_PROJECT_ADD: &str = "cancel_project_add";

/// The hello features a peer announced.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Features {
    pub flow_control: bool,
    pub raw_terminal: bool,
    pub link_credit: bool,
    pub heartbeat: bool,
    pub terminal_size: bool,
    pub screen_frames: bool,
    pub size_owner: bool,
    pub repo_avatars: bool,
    pub force_stop: bool,
    pub release_notes: bool,
    pub pty_restart: bool,
    pub lead_harness: bool,
    pub lead_harness_default: bool,
    pub lead_chat_handoff: bool,
    pub withdraw_relays: bool,
    pub idle_shutdown: bool,
    pub lead_restart: bool,
    pub lead_clear: bool,
    pub session_images: bool,
    pub tool_images: bool,
    pub project_icons: bool,
    pub send_now: bool,
    pub send_repeats: bool,
    pub antigravity_harness: bool,
    pub antigravity_lead: bool,
    pub session_context: bool,
    pub lead_threads: bool,
    pub lead_thread_clear: bool,
    pub tool_install: bool,
    pub setup_status: bool,
    pub lead_codex_sign_in: bool,
    pub cli_auto_update: bool,
    pub merge_line: bool,
    pub skills_sh_filters: bool,
    pub ask_notices: bool,
    pub archive_on_merge: bool,
    pub helper_agent_settings: bool,
    pub chat_agent: bool,
    pub agent_protections: bool,
    pub cancel_project_add: bool,
}

impl Features {
    pub const ALL: Features = Features {
        flow_control: true,
        raw_terminal: true,
        link_credit: true,
        heartbeat: true,
        terminal_size: true,
        screen_frames: true,
        size_owner: true,
        repo_avatars: true,
        force_stop: true,
        release_notes: true,
        pty_restart: true,
        lead_harness: true,
        lead_harness_default: true,
        lead_chat_handoff: true,
        withdraw_relays: true,
        idle_shutdown: true,
        lead_restart: true,
        lead_clear: true,
        session_images: true,
        tool_images: true,
        project_icons: true,
        send_now: true,
        send_repeats: true,
        antigravity_harness: true,
        antigravity_lead: true,
        session_context: true,
        lead_threads: true,
        lead_thread_clear: true,
        tool_install: true,
        setup_status: true,
        lead_codex_sign_in: true,
        cli_auto_update: true,
        merge_line: true,
        skills_sh_filters: true,
        ask_notices: true,
        archive_on_merge: true,
        helper_agent_settings: true,
        chat_agent: true,
        agent_protections: true,
        cancel_project_add: true,
    };

    /// Unknown names are a newer peer's, so they are ignored.
    pub fn parse(names: &[String]) -> Self {
        let has = |feature: &str| names.iter().any(|name| name == feature);
        Self {
            flow_control: has(FLOW_CONTROL),
            raw_terminal: has(RAW_TERMINAL),
            link_credit: has(LINK_CREDIT),
            heartbeat: has(HEARTBEAT),
            terminal_size: has(TERMINAL_SIZE),
            screen_frames: has(SCREEN_FRAMES),
            size_owner: has(SIZE_OWNER),
            repo_avatars: has(REPO_AVATARS),
            force_stop: has(FORCE_STOP),
            release_notes: has(RELEASE_NOTES),
            pty_restart: has(PTY_RESTART),
            lead_harness: has(LEAD_HARNESS),
            lead_harness_default: has(LEAD_HARNESS_DEFAULT),
            lead_chat_handoff: has(LEAD_CHAT_HANDOFF),
            withdraw_relays: has(WITHDRAW_RELAYS),
            idle_shutdown: has(IDLE_SHUTDOWN),
            lead_restart: has(LEAD_RESTART),
            lead_clear: has(LEAD_CLEAR),
            session_images: has(SESSION_IMAGES),
            tool_images: has(TOOL_IMAGES),
            project_icons: has(PROJECT_ICONS),
            send_now: has(SEND_NOW),
            send_repeats: has(SEND_REPEATS),
            antigravity_harness: has(ANTIGRAVITY_HARNESS),
            antigravity_lead: has(ANTIGRAVITY_LEAD),
            session_context: has(SESSION_CONTEXT),
            lead_threads: has(LEAD_THREADS),
            lead_thread_clear: has(LEAD_THREAD_CLEAR),
            tool_install: has(TOOL_INSTALL),
            setup_status: has(SETUP_STATUS),
            lead_codex_sign_in: has(LEAD_CODEX_SIGN_IN),
            cli_auto_update: has(CLI_AUTO_UPDATE),
            merge_line: has(MERGE_LINE),
            skills_sh_filters: has(SKILLS_SH_FILTERS),
            ask_notices: has(ASK_NOTICES),
            archive_on_merge: has(ARCHIVE_ON_MERGE),
            helper_agent_settings: has(HELPER_AGENT_SETTINGS),
            chat_agent: has(CHAT_AGENT),
            agent_protections: has(AGENT_PROTECTIONS),
            cancel_project_add: has(CANCEL_PROJECT_ADD),
        }
    }

    pub fn names(self) -> Vec<String> {
        [
            (self.flow_control, FLOW_CONTROL),
            (self.raw_terminal, RAW_TERMINAL),
            (self.link_credit, LINK_CREDIT),
            (self.heartbeat, HEARTBEAT),
            (self.terminal_size, TERMINAL_SIZE),
            (self.screen_frames, SCREEN_FRAMES),
            (self.size_owner, SIZE_OWNER),
            (self.repo_avatars, REPO_AVATARS),
            (self.force_stop, FORCE_STOP),
            (self.release_notes, RELEASE_NOTES),
            (self.pty_restart, PTY_RESTART),
            (self.lead_harness, LEAD_HARNESS),
            (self.lead_harness_default, LEAD_HARNESS_DEFAULT),
            (self.lead_chat_handoff, LEAD_CHAT_HANDOFF),
            (self.withdraw_relays, WITHDRAW_RELAYS),
            (self.idle_shutdown, IDLE_SHUTDOWN),
            (self.lead_restart, LEAD_RESTART),
            (self.lead_clear, LEAD_CLEAR),
            (self.session_images, SESSION_IMAGES),
            (self.tool_images, TOOL_IMAGES),
            (self.project_icons, PROJECT_ICONS),
            (self.send_now, SEND_NOW),
            (self.send_repeats, SEND_REPEATS),
            (self.antigravity_harness, ANTIGRAVITY_HARNESS),
            (self.antigravity_lead, ANTIGRAVITY_LEAD),
            (self.session_context, SESSION_CONTEXT),
            (self.lead_threads, LEAD_THREADS),
            (self.lead_thread_clear, LEAD_THREAD_CLEAR),
            (self.tool_install, TOOL_INSTALL),
            (self.setup_status, SETUP_STATUS),
            (self.lead_codex_sign_in, LEAD_CODEX_SIGN_IN),
            (self.cli_auto_update, CLI_AUTO_UPDATE),
            (self.merge_line, MERGE_LINE),
            (self.skills_sh_filters, SKILLS_SH_FILTERS),
            (self.ask_notices, ASK_NOTICES),
            (self.archive_on_merge, ARCHIVE_ON_MERGE),
            (self.helper_agent_settings, HELPER_AGENT_SETTINGS),
            (self.chat_agent, CHAT_AGENT),
            (self.agent_protections, AGENT_PROTECTIONS),
            (self.cancel_project_add, CANCEL_PROJECT_ADD),
        ]
        .into_iter()
        .filter(|&(on, _)| on)
        .map(|(_, name)| name.to_string())
        .collect()
    }

    pub fn supports_harness(&self, harness: &str) -> bool {
        match harness {
            "antigravity" => self.antigravity_harness,
            _ => true,
        }
    }

    pub fn or_claude<'a>(&self, harness: &'a str) -> &'a str {
        if self.supports_harness(harness) {
            harness
        } else {
            "claude"
        }
    }

    pub fn supports_lead_harness(&self, harness: &str) -> bool {
        match harness {
            "claude" | "codex" => true,
            "antigravity" => self.antigravity_lead,
            _ => false,
        }
    }

    pub fn saves_lead_defaults(&self, harness: &str) -> bool {
        match harness {
            "claude" => true,
            "codex" => self.lead_chat_handoff,
            "antigravity" => self.antigravity_lead,
            _ => false,
        }
    }

    pub fn supports_lead_sign_in(&self, harness: &str) -> bool {
        match harness {
            "codex" => self.lead_codex_sign_in,
            _ => false,
        }
    }
}

/// Event bytes a stream may have unread at the client before the server waits for `Credit`.
pub const STREAM_WINDOW: u64 = 512 * 1024;

/// The v0.7 `AppError` envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireError {
    pub code: String,
    pub message: String,
    pub remedy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_transcript: Option<StaleTranscript>,
}

/// The numbers a `stale_transcript` refusal carries; absent from every other error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleTranscript {
    pub rev: u64,
    pub committed_rev: u64,
    pub missing_turns: u64,
}

impl WireError {
    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            code: "internal".into(),
            message: message.into(),
            remedy: None,
            stale_transcript: None,
        }
    }

    /// A frame the peer should never have sent.
    pub fn protocol(message: impl Into<String>) -> Self {
        Self {
            code: "protocol_error".into(),
            message: message.into(),
            remedy: None,
            stale_transcript: None,
        }
    }

    /// A well-formed request this server cannot decode: a newer client's
    /// command, or arguments this build does not accept.
    pub fn unreadable_request() -> Self {
        Self {
            code: "unreadable_request".into(),
            message: "The server couldn't read that request.".into(),
            remedy: Some("Update the Hyprlayer server on this host.".into()),
            stale_transcript: None,
        }
    }

    /// A command this server knows, sent with arguments it can't decode: a missing or mistyped
    /// field. `detail` is the decoder's own line, which names the field.
    pub fn invalid_request(command: &str, detail: &str) -> Self {
        Self {
            code: "invalid_request".into(),
            message: format!("The server couldn't read the {command} request: {detail}."),
            remedy: None,
            stale_transcript: None,
        }
    }

    pub fn unreadable_response() -> Self {
        Self {
            code: "unreadable_response".into(),
            message: "The app couldn't read the server's reply.".into(),
            remedy: Some("Update the Hyprlayer app.".into()),
            stale_transcript: None,
        }
    }

    pub fn unsupported_command() -> Self {
        Self {
            code: "unsupported_command".into(),
            message: "The server doesn't support this yet.".into(),
            remedy: Some("Update the Hyprlayer server on this host.".into()),
            stale_transcript: None,
        }
    }

    pub fn chat_agent_unsupported() -> Self {
        Self {
            code: "chat_agent_unsupported".into(),
            message: "This server doesn't support starting a chat as an agent yet.".into(),
            remedy: Some("Update the Hyprlayer server on this host.".into()),
            stale_transcript: None,
        }
    }

    pub fn agent_protections_unsupported() -> Self {
        Self {
            code: "agent_protections_unsupported".into(),
            message: "This server doesn't support agent protections yet.".into(),
            remedy: Some("Update the Hyprlayer server on this host.".into()),
            stale_transcript: None,
        }
    }

    pub fn disconnected() -> Self {
        Self {
            code: "server_disconnected".into(),
            message: "The connection to the Hyprlayer server closed.".into(),
            remedy: None,
            stale_transcript: None,
        }
    }

    /// `ours` is the version of the side raising the mismatch; `theirs` is the
    /// peer's. Only the side that is *older* gets a remedy — it has no
    /// self-upgrade path — so this reads the same regardless of which side calls
    /// it: a client older than the server it just connected to learns to update
    /// itself, and a newer client evicting an older server gets no remedy text
    /// because it already knows what to do next (Phase 4 §5).
    pub fn version_mismatch(ours: u32, theirs: u32) -> Self {
        let remedy = (ours < theirs).then(|| "Update this app to match the newer server.".into());
        Self {
            code: "protocol_version_mismatch".into(),
            message: format!(
                "The app and server use different protocol versions ({ours} and {theirs})."
            ),
            remedy,
            stale_transcript: None,
        }
    }
}

/// Strict equality, not a range; the refusal names both versions.
pub fn check_version(peer: u32) -> Result<(), WireError> {
    if peer == PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(WireError::version_mismatch(PROTOCOL_VERSION, peer))
    }
}

/// One control-plane line. The first line each way is `Hello`; a `Request` is
/// answered by the `Response` carrying its id; an `Event` is unsolicited.
/// `StreamRequest`/`StreamResponse` are the streaming form (Phase 4 §1): the
/// response carries a stream id, and the events that follow are data-plane
/// frames tagged with it (`frame::encode_stream_frame`) rather than more
/// control-plane lines — a second request/response type parameter, not a
/// variant of `Req`/`Resp`, because a streaming command's response shape
/// (a value plus a stream id) differs from a plain command's.
///
/// Externally tagged so a large body deserializes straight into its type
/// instead of through serde's buffered `Content`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlFrame<Req, Resp, StreamReq, StreamResp, Ev> {
    Hello {
        protocol_version: u32,
        /// SHA-256 of the server's own executable. Same-protocol builds are
        /// wire-compatible but not behaviour-identical, so this is what lets a
        /// client notice it is attached to an older server. Optional so that
        /// peers from before the field ignore it and are read as unknown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        build: Option<String>,
        /// The server's own semver, which clients compare against their
        /// minimum. Absent from servers up to 0.8.2.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        /// What this side can read beyond the base protocol, such as `FLOW_CONTROL`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        features: Vec<String>,
        /// The server's per-stream credit window; the client returns credit in step with it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stream_window: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        os: Option<String>,
    },
    Refused {
        error: WireError,
    },
    Request {
        id: u64,
        body: Req,
    },
    Response {
        id: u64,
        outcome: Outcome<Resp>,
    },
    StreamRequest {
        id: u64,
        body: StreamReq,
    },
    StreamResponse {
        id: u64,
        outcome: Outcome<StreamResp>,
    },
    Event {
        event: Ev,
        /// Per connection and contiguous, so a jump is a gap. Absent from older servers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
    },
    /// The server dropped `count` events from `first_seq` for a client that stopped reading.
    EventsMissed {
        first_seq: u64,
        count: u64,
    },
    /// Client-side cancellation of a stream opened over the data plane.
    Cancel {
        stream_id: u64,
    },
    /// The client consumed `bytes` of a stream's events; the server may send that many more.
    Credit {
        stream_id: u64,
        bytes: u64,
    },
    /// The sender read `bytes` more of the connection, the last of them `read_us` after its
    /// hello; its peer may have that many more in flight.
    Received {
        bytes: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read_us: Option<u64>,
    },
    /// To a `HEARTBEAT` peer gone quiet; it answers `Pong`.
    Ping,
    Pong,
    Shutdown,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome<T> {
    Ok(T),
    Err(WireError),
}

impl<T> From<Result<T, WireError>> for Outcome<T> {
    fn from(result: Result<T, WireError>) -> Self {
        match result {
            Ok(value) => Outcome::Ok(value),
            Err(error) => Outcome::Err(error),
        }
    }
}

impl<T> From<Outcome<T>> for Result<T, WireError> {
    fn from(outcome: Outcome<T>) -> Self {
        match outcome {
            Outcome::Ok(value) => Ok(value),
            Outcome::Err(error) => Err(error),
        }
    }
}
