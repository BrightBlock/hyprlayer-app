//! Per-harness capability layer.
//!
//! Claude, codex, and opencode express "what may this stage's agent do" with
//! different primitives: Claude takes per-command `allowed`/`disallowed` tool
//! lists, codex takes a sandbox + approval [`CodexPosture`], and opencode drives
//! its own permission model over HTTP. This module is the single place that maps
//! a `(harness, stage)` pair onto the primitive its driver understands, so the
//! launch path stays a thin consumer instead of re-deriving policy per arm.
//!
//! See ADR-0007 for the divergence surface and the guardrails codex cannot
//! reproduce (per-command deny, the Ship publishing agent).

use hyprlayer_models::PermissionMode;

use crate::agent::Harness;
use crate::antigravity::AgyPosture;
use crate::codex::CodexPosture;
use crate::pipeline::{SessionAgent, Stage, agent_for, policy_for};

pub struct ClaudePolicy {
    pub permission_mode: PermissionMode,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub agent: Option<SessionAgent>,
    pub review_notes: bool,
}

pub struct CodexPolicy {
    pub permission_mode: PermissionMode,
    pub posture: CodexPosture,
}

pub struct OpencodePolicy {
    pub permission_mode: PermissionMode,
}

pub struct AntigravityPolicy {
    pub permission_mode: PermissionMode,
    pub posture: AgyPosture,
    pub review_notes: bool,
}

/// A stage's guardrails, lowered onto the primitive the chosen harness enforces.
pub enum LaunchPolicy {
    Claude(ClaudePolicy),
    Codex(CodexPolicy),
    Opencode(OpencodePolicy),
    Antigravity(AntigravityPolicy),
}

impl LaunchPolicy {
    /// The mode the session launches in, after the stage default fills an unset request.
    pub fn permission_mode(&self) -> PermissionMode {
        match self {
            LaunchPolicy::Claude(policy) => policy.permission_mode,
            LaunchPolicy::Codex(policy) => policy.permission_mode,
            LaunchPolicy::Opencode(policy) => policy.permission_mode,
            LaunchPolicy::Antigravity(policy) => policy.permission_mode,
        }
    }
}

/// Resolve the launch policy for a stage on a given harness. `requested` is the
/// user's explicit permission-mode override (from the UI toggle); when absent the
/// stage's own default applies.
pub fn launch_policy(
    harness: Harness,
    stage: Stage,
    requested: Option<PermissionMode>,
) -> LaunchPolicy {
    let base = policy_for(stage);
    let permission_mode = requested.unwrap_or(base.permission_mode);
    match harness {
        Harness::Claude => LaunchPolicy::Claude(ClaudePolicy {
            permission_mode,
            allowed_tools: base.allowed_tools,
            disallowed_tools: base.disallowed_tools,
            agent: agent_for(stage),
            review_notes: stage == Stage::Implement,
        }),
        Harness::Codex => LaunchPolicy::Codex(CodexPolicy {
            permission_mode,
            posture: codex_posture(stage, permission_mode),
        }),
        Harness::Opencode => LaunchPolicy::Opencode(OpencodePolicy { permission_mode }),
        Harness::Antigravity => LaunchPolicy::Antigravity(AntigravityPolicy {
            permission_mode,
            posture: AgyPosture::for_stage(stage, permission_mode),
            review_notes: stage == Stage::Implement,
        }),
    }
}

/// Whether a codex Lead may write its owned worktrees. It never asks, so a mode in which claude
/// would ask before an edit leaves it only its scratch folder.
pub fn codex_lead_edits(mode: PermissionMode) -> bool {
    !matches!(
        mode,
        PermissionMode::Plan | PermissionMode::DontAsk | PermissionMode::Default
    )
}

/// Lower a stage's intent onto codex's sandbox + approval posture.
///
/// The base posture comes from the permission mode, but some stages carry an
/// intent the mode alone cannot express — most sharply Validate, a read-only
/// audit that must never mutate the tree regardless of the mode the session runs
/// under. Codex has no per-command deny, so this is the only lever available.
pub fn codex_posture(stage: Stage, mode: PermissionMode) -> CodexPosture {
    let mut posture = CodexPosture::from_permission_mode(mode);
    match stage {
        Stage::Validate => {
            posture.sandbox = "read-only";
            posture.approval_policy = "on-request";
            posture.network_access = false;
        }
        // Commit's contract is "commit, but never push without a yes." Claude
        // leaves `git push` off its allow list, so Default mode asks first. Codex
        // has no per-command lists, so the closest equivalent is to require
        // approval before *any* command runs — a push included — even under
        // AcceptEdits or Bypass, which would otherwise auto-run it. The push still
        // goes through once the user approves; it just cannot happen silently.
        Stage::Commit => {
            posture.approval_policy = "untrusted";
            posture.sandbox = "workspace-write";
            posture.network_access = true;
        }
        // Research explores: on codex its collaboration turn runs a long tail of
        // read-only commands, and `untrusted` raises an approval card for every
        // one of them. Soften the approval only in the mode that would have
        // produced `untrusted`, so a mode the user chose deliberately is left
        // alone. The sandbox stays writable — the second turn writes the
        // document — and research legitimately fetches.
        Stage::Research if mode == PermissionMode::Default => {
            posture.approval_policy = "on-request";
        }
        _ => {}
    }
    posture
}
