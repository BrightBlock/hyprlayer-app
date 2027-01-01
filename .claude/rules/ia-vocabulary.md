# hyprlayer-core vocab & naming conventions

## Glossary

| Term | Means |
|---|---|
| **agent** | UI umbrella term for an LLM conversation |
| **harness** | chat runtime driven via `AgentDriver` trait (claude, codex, opencode, antigravity) |
| **engine** | opaque CLI binary the multiplexer runs in a PTY |
| **provider** | model vendor (Anthropic, OpenAI, etc.) |

## Typed vocabulary (never re-declare string literals)

All closed-vocabulary types live in `crates/hyprlayer-models` and `crates/hyprlayer-core`
with `serde`. The GPUI desktop imports them directly from Rust — **never re-declare them
as raw `String`s or ad-hoc enums**.

| Type | Location |
|---|---|
| `Stage` | `crates/hyprlayer-models/src/agent.rs` |
| `SessionState` | `crates/hyprlayer-models/src/session.rs` |
| `CutBy` | `crates/hyprlayer-models/src/session.rs` |
| `CommandCause` | `crates/hyprlayer-models/src/session.rs` |
| `WorktreeMode` | `crates/hyprlayer-models/src/workstream.rs` |
| `WorkstreamStatus` | `crates/hyprlayer-models/src/workstream.rs` |
| `Harness` | `crates/hyprlayer-models/src/agent.rs` |
| `PermissionMode` | `crates/hyprlayer-models/src/agent.rs` |
| `DocType` / `DocStatus` / `DocScope` | `crates/hyprlayer-core/src/docs/vocab.rs` |
| `GoalStatus` / `GoalStep` / `GoalPauseReason` / `GoalEndReason` / `GoalSource` | `crates/hyprlayer-models/src/goal.rs` |
| `SessionOrigin` | `crates/hyprlayer-models/src/session.rs` |
| `AgentControlLevel` / `PtyAgentState` / `ActionKind` | `crates/hyprlayer-models/src/agent_control.rs` |
| `LeadRuleScope` | `crates/hyprlayer-core/src/settings.rs` |
| `LeadQueueState` | `crates/hyprlayer-models/src/agent_control.rs` |
| `LeadMessageKind` / `LeadMessageState` / `LeadHandoverState` / `LeadHandoverUpdate` / `LeadReviewReason` / `LeadReviewDecision` / `LeadRisk` / `LeadEvent` | `crates/hyprlayer-models/src/lead_threads.rs` |
| `MergeEntryState` / `MergeLineState` / `MergePlace` / `MergeHold` / `MergeStop` / `MergeBlock` / `MergeRefusal` | `crates/hyprlayer-models/src/merge_line.rs` |
| `MergeMethod` | `crates/hyprlayer-models/src/workstream.rs` |
| `LeadNeed` / `ThoughtsStatus` / `FolderProblem` | `crates/hyprlayer-core/src/runtime/setup.rs` |
| `ConflictKind` | `crates/hyprlayer-core/src/agent_bundle.rs` |
| `WatchLine` / `WatchDown` / `WatchHeadline` / `WatchNeedKind` / `WatchQueueState` / `WatchServerState` | `crates/hyprlayer-models/src/watch.rs` |

SQLite columns stay TEXT. Core `parse()` functions do tolerant parsing so legacy
rows keep loading.

## RPC surface

- Command naming: `domain_verb` (`create_workstream`, `start_stage_session`)
- Unused: `agent_*` prefix — the convention is `domain_verb`. PTY commands use `pty_*`.
- Every RPC command returns the `AppError` / `WireError` envelope (typed error with code + remedy)

## Avoid these

- `claude_session_id` — it stores the active harness session id, not just Claude. Renaming to `harness_session_id` is pending.
- `TerminalEngine` — "engine" means an opaque CLI binary, not a terminal emulator.

See `docs/adr/0004-vocabulary-standard.md` for the full decision.