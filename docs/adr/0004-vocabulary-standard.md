# ADR 0004: Vocabulary standard — typed enums and naming glossary

**Status:** accepted · 2026-07-05 · amended 2026-10 (DocKind is DocType/DocStatus/DocScope, `crates/hyprlayer-core/src/docs/vocab.rs`)

## Decision

All closed-vocabulary domain types (`Stage`, `SessionState`, `WorktreeMode`, `Harness`,
`PermissionMode`, `DocType`, `DocStatus`, `DocScope`, `GoalStatus`, `SessionOrigin`,
`AgentControlLevel`, `PtyAgentState`, `ActionKind`, `LeadRuleScope`, `LeadQueueState`, and the lead
thread words in `lead_threads.rs`) are defined as
Rust enums with `serde` in `crates/hyprlayer-models` or `crates/hyprlayer-core`. The
GPUI desktop imports them directly and must never re-declare them as raw strings or
ad-hoc enums.

### Glossary

| Term | Definition |
|---|---|
| **agent** | UI umbrella term for an LLM conversation session |
| **harness** | Chat runtime driven via the `AgentDriver` trait (claude, codex, opencode) |
| **engine** | Opaque CLI binary the multiplexer runs in a PTY |
| **provider** | Model vendor (Anthropic, OpenAI, etc.) |

### Naming rules

- RPC commands: `domain_verb` (e.g. `create_workstream`, `start_stage_session`)
- PTY commands: `pty_*` (e.g. `pty_agent_write`, `pty_agent_resize`) — not `agent_*`
- SQLite columns stay TEXT; core `parse()` functions do tolerant parsing so
  legacy rows keep loading without a migration
- Cross-layer identifiers use `harness`, not harness-specific names
  (`harness_session_id`, not `claude_session_id`)

### Crate discipline

| If a type is... | Put it in... |
|---|---|
| A shared vocabulary enum (`Stage`, `Harness`, `DocType`, `PermissionMode`) | `crates/hyprlayer-models/` or `crates/hyprlayer-core/src/docs/vocab.rs` — never re-declared |
| Feature-owned domain data | `crates/hyprlayer-desktop/src/features/<feature>/` |
| Used by two or more features | Graduate to `crates/hyprlayer-ui/` or `crates/hyprlayer-client/` |

## Rationale

A single source of truth in `hyprlayer-models` / `hyprlayer-core` eliminates drift across
the server, client, and desktop crates and makes every match exhaustive at compile time.
Tolerant parsing keeps the TEXT columns backward-compatible.

## Consequences

- Adding a new stage/harness/mode variant requires updating the Rust enum and any
  tolerant parser to accept the new string; the compiler flags every incomplete match in
  the desktop client.
- Renaming `claude_session_id` → `harness_session_id` requires a DB migration
  (column rename + event field rename).