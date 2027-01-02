# ADR 0008: The Rust runtime library boundary — models → core facade → app shell

**Status:** accepted · 2026-08-30 · amended 2026-09-03 (`HyprlayerRuntime` runs in
`hyprlayer-server`, ADR-0009) · amended 2026-09-18 (nothing in the workspace reads provider
credentials) · amended 2026-10-06 (Cloud sign-in loopback is a desktop carve-out; `ProviderHttp`
form-POSTs too) · amended 2026-12-01 (`ProviderHttp` GETs bytes for `AvatarService`) · amended
2026-12-03 (`hyprlayer_client::update` is a named curl exception)

## Decision

The Rust workspace separates the headless runtime library from the desktop client:

```text
hyprlayer-models
        ↓
hyprlayer-core
  HyprlayerRuntime facade
        ↓
hyprlayer-server          ← socket / SSH relay →   hyprlayer-client → hyprlayer-ui → hyprlayer-desktop
```

`hyprlayer-models` holds dependency-light serialized contracts (`serde` is its only
dependency; no Tokio, filesystem, process, Git, database, PTY, notification, HTTP, or
GUI framework dependency). `hyprlayer-core` is the application engine and exposes the
supported Rust API: `HyprlayerRuntime`, its service handles, operational request/result
types, model re-exports, and `CoreError`. `hyprlayer-server` hosts the runtime process
(ADR-0009), and `hyprlayer-client` / `hyprlayer-ui` / `hyprlayer-desktop` (ADR-0013)
implement the GPUI desktop client and desktop-only carve-outs enumerated below.

### Type ownership

- Selected cross-consumer durable domain and event contracts belong in
  `hyprlayer-models`. This is a deliberately small dependency-light contract crate,
  not a requirement that every serialized value move there.
- Device-local/mixed `AppSettings` is the explicit exception: the value and
  `SettingsStore` stay together in core because the file mixes secrets, provider
  configuration, and desktop preferences that are not a portable public model
  contract.
- Operational requests/results and service handles belong in
  `hyprlayer-core::runtime::<service>`.
- Client-only error envelopes (`AppError`) and desktop UI state stay in
  `hyprlayer-client` / `hyprlayer-desktop`, with explicit `From` conversions.
- Concrete provider protocols, stores, Git/process implementations, and registries
  remain internal core implementation details.
- The supported facade surface is declared at `hyprlayer-core`'s crate root and
  documented in `docs/architecture/rust-runtime-library.md`; everything else is
  implementation detail with no stability promise.

### Runtime events

`hyprlayer-models::RuntimeEvent` contains, among others:

```rust
pub enum RuntimeEvent {
    ConfigChanged,
    BinariesChanged,
    ThoughtsIndexUpdated {
        update: ThoughtsIndexUpdateKind,
        ids: Vec<String>,
    },
    ProjectsChanged,
    PrStatusChanged {
        workstream_id: String,
    },
    WorktreeChanged {
        workstream_id: String,
    },
    WorkstreamBranchChanged {
        workstream_id: String,
        branch: String,
        previous: String,
    },
    SessionLifecycle {
        session_id: String,
        workstream_id: String,
        state: SessionState,
    },
    ScriptRunChanged {
        workstream_id: String,
        kind: ScriptKind,
        phase: RunPhase,
        exit_code: Option<i32>,
        port: Option<u16>,
    },
    ProjectCreateProgress {
        op_id: String,
        step: CreateStep,
        status: StepStatus,
        detail: Option<String>,
    },
    DocStateChanged {
        ids: Vec<String>,
        change: DocStateChange,
    },
}

pub enum ThoughtsIndexUpdateKind {
    Updated,
    Removed,
    Rescanned,
}

pub enum DocStateChange {
    Read,
    Agent,
}
```

The desktop client maps each `RuntimeEvent` variant in `crates/hyprlayer-desktop/src/events.rs`
(`events::topics_for`) to invalidate matching `Query<K, T>` entities (`ProjectsChanged` is a
no-op because commands already invalidate project queries through their own result path).
Desktop-local signals (such as Omarchy theme changes and quit requests) stay in
`hyprlayer-desktop` and never become `RuntimeEvent` variants.

### The supported facade surface

```rust
impl HyprlayerRuntime {
    pub async fn open(options: RuntimeOptions) -> Result<Arc<Self>>;
    pub async fn start(&self) -> Result<()>;
    pub fn set_foreground(&self, foreground: bool);
    pub async fn shutdown(&self) -> ShutdownReport;
    pub fn shutdown_now(&self);
    pub fn subscribe(&self) -> broadcast::Receiver<RuntimeEvent>;
    pub fn worktree_root(&self) -> &Path;

    pub fn settings(&self) -> SettingsService<'_>;
    pub fn providers(&self) -> ProviderService<'_>;
    pub fn sessions(&self) -> SessionService<'_>;
    pub fn projects(&self) -> ProjectService<'_>;
    pub fn library(&self) -> LibraryService<'_>;
    pub fn agents(&self) -> AgentService<'_>;
    pub fn prompts(&self) -> PromptService<'_>;
    pub fn workstreams(&self) -> WorkstreamService<'_>;
    pub fn attachments(&self) -> AttachmentService<'_>;
    pub fn terminals(&self) -> TerminalService<'_>;
    pub fn scripts(&self) -> ScriptService<'_>;
}
```

All service methods are `pub async fn` returning `Result<T>` unless noted otherwise.
Named request/result types are public operational DTOs beside their service; the
durable values they carry reuse `hyprlayer-models`. Concrete stores, provider
clients, and registries are never accepted by the public API. In outline, by
service:

| Service | Covers |
|---|---|
| `SettingsService` | settings get/set/patch, binary status/override/redetect, config migration |
| `ProviderService` | provider status/catalog/auth/logout, model discovery, Ollama sync, title generation |
| `SessionService` | list/start/resume/restart/rewind, log/log-after, attach/send/answer/approve/interrupt/kill, session config |
| `ProjectService` | bootstrap, inspect, import (repo/folder)/clone/remove/reorder, profiles, backend health, thoughts sync, onboarding, create/publish, GitHub owners |
| `LibraryService` | query/get/save/patch-frontmatter/create, reindex, thoughts git status |
| `AgentService` | list/read/save/install/update/remove, bundle status/install/repair |
| `PromptService` | list, import preview/apply, export |
| `WorkstreamService` | list/create/rename/update/archive/restore/purge/reprovision, git status, PR status, documents |
| `AttachmentService` | import, save |
| `TerminalService` | open/attach/write/resize/close, open-agent, capture session |
| `ScriptService` | settings, run/stop/output/runtime, run-lifecycle |

The exact request/result struct for each method is reviewed per-service as each
phase lands it; this table is the reviewed initial surface, not a promise that it
never grows — nor a description of what landed. Several phases diverged from it
deliberately (`SettingsService` has no patch DTO, `SessionService` no
`start`/`send`/`answer` under those names, several services take plain arguments
where the outline implies a Request struct).
`docs/architecture/rust-runtime-library.md` enumerates the surface as it exists
and records each divergence; read it, not this table, to write against the facade.

`SessionAttachment` and `TerminalAttachment` own their bounded
receivers and cancellation-on-drop behavior. Adding a method after the facade is
declared (phase 7) requires an API-doc update and a headless integration test.

## Explicit desktop carve-outs

The following remain in `hyprlayer-client` / `hyprlayer-desktop`, by design, for the life of
this architecture — not a temporary gap the runtime will eventually absorb:

- Per-identifier profile path resolution (`hyprlayer_client::paths`).
- Editor discovery, editor icons, and editor launching (`hyprlayer_client::editors`).
- Sound playback, Full Disk Access status/UI, and opening system settings.
- Windows, menus, native file pickers, URL/path openers, OS notifications, and updater UI.
- Foreground/focus observation feeding foreground state to the server's PR watcher.
- Omarchy theme polling; core's `omarchy.rs` helpers take their paths as explicit parameters.
- The Cloud sign-in loopback and the browser open it waits on (ADR-0011): core's
  `account::loopback`, run by `hyprlayer-desktop/src/features/account/`, because the browser's
  `localhost` is the desktop's.

All other HTTP calls belong to core with their owning service (`ProviderHttp`).

## Boundary rules

These are review rules, not a build gate.

**Manifests.** `hyprlayer-models` depends on `serde` and nothing else. Neither
`hyprlayer-models`, `hyprlayer-core`, nor `hyprlayer-server` depends on GPUI or any desktop
GUI framework. The desktop client keeps no HTTP client of its own; network calls belong to
the core service that owns them, reached through the `ProviderHttp` port. Three named
exceptions stay in `hyprlayer-client`:

- **`hyprlayer_client::provision`** fetches a remote host's `hyprlayer-server` binary by
  shelling out to `curl` (`CREATE_NO_WINDOW` on Windows via `supervisor::hide_console`),
  because provisioning is SSH-to-another-machine and lives in the client by construction.
- **`hyprlayer_client::update`** fetches Hyprlayer's update manifests and release artifacts by
  shelling out to `curl`, taking https only (plus http to a loopback test server when
  `HYPRLAYER_UPDATE_BASE` points it at one) and trusting nothing it downloads until
  `minisign-verify` verifies it against Hyprlayer's built-in release public key.
- **`ProviderHttp`** supports GET-to-`String`, form-POST (ADR-0011), and GET-to-bytes
  (`AvatarService`), keeping all server-side network calls inside core.

**Core.** No desktop-framework imports in `hyprlayer-core` or `hyprlayer-models`. Core
modules outside `runtime/` do not import `crate::runtime`; they take policy values as
parameters so primitives stay self-contained. Each provider folder (`claude/`, `codex/`,
`opencode/`, `antigravity/`) implements `contract/` and may depend only on `contract/`,
`error`, `models`, `agent_protections`, `mcp_tools`, `pipeline`, `process`, `redact`,
`shell`, `slash`, `task_list`, and `tool_actions`, never on `agent`, `runtime`, `store`,
`settings`, `index`, `skills`, `chat_agent`, or another provider folder.

**The desktop client.** `hyprlayer-client` / `hyprlayer-ui` / `hyprlayer-desktop` never hold
a `Db` handle or run SQLite transactions — every database transaction belongs to the core
service inside `hyprlayer-server`. They never write or decode raw SQLite session-event rows,
never sequence worktree create/remove/archive/restore/purge, never spawn PTYs, and never run
Setup/Archive lifecycle gates.
lock). It does not construct or drive providers, or dial out to them — that is
`runtime::providers` and `runtime::sessions`; `ClaudeProbe` and `CodexProbe` are the
Settings → Binaries version probes and stay in the shell. It holds no document,
agent, bundle, or project provisioning policy.

**Known divergences, carried deliberately.** The 2026-08-31 audit of the
command-module disposition table found 12 of 19 rows matching and 7 partial, all of
them deferred phase 4/5 work rather than phase 7 regressions. `commands/harnesses.rs`
still reads and writes OpenCode's auth and config files directly through
`opencode::config`. `commands/mod.rs` still holds `ensure_registered_project` and
`effective_for`. `commands/system.rs` normalizes branch prefixes and reconciles
Claude model keys. `commands/sessions.rs` validates OpenCode model support in
`set_session_model`. `commands/titles.rs` composes model resolution and title
sanitization. `commands/workstreams.rs` fires the Setup script itself after
`create()` returns — moving it inside the locked `create()` would hold the project
lock for the whole setup timeout and serialise concurrent creates, a concurrency
change no phase specified — and holds an mtime concurrency check plus PR
attach/merge sequencing. These are the seven; anything else that looks like one is
new.

*(Amended 2026-09-19 — six now. Remote hosts (ADR-0009) turned the
`commands/harnesses.rs` divergence into a bug: its `auth.json` and `opencode.json`
I/O ran on the client's disk, so OpenCode keys added in Settings never reached a
remote server. Those four commands now call `ProviderService` over RPC.)*

## Hermetic construction

`HyprlayerRuntime::open` is hermetic: it touches no home-directory or global
provider state outside explicitly supplied paths and configured
project/thoughts/worktree roots. Core operations do not call `dirs::home_dir`,
read `HOME`/`XDG`/`PATH` directly, or call `std::env::current_dir`; apart from the
two exceptions named below, every such read is routed through an explicit
`RuntimeEnvironment`/`RuntimePaths` value supplied at `open`. Hermeticity
constrains core's *own* reads; it says nothing
about what child processes (PTY terminals, provider CLIs) inherit — they receive
the captured desktop environment verbatim, so user shells keep `SSH_AUTH_SOCK`,
locale, and custom variables.

*(Amended 2026-12-22 — the tracked exception is fixed.)* `config/types.rs` expanded
the CLI config's `~` with `shellexpand::tilde`, which asks `dirs::home_dir`. On Windows
that reads Known Folders and ignores `USERPROFILE`, so a sandboxed onboarding wrote into
the real profile's thoughts repo. Core now expands the config's `~` with
`repos::expand_user_path` and the runtime's `home_dir`, `thoughts_root` takes that home,
and what core writes to the config or hands the CLI is already absolute, since the CLI
expands `~` through Known Folders. `clippy.toml` disallows `dirs::home_dir` workspace-wide; outside core,
`std::env::home_dir` is the lookup.

Two ambient reads are outside the rule's shape and need naming, because a scan for
`dirs::`/`current_dir` never sees them: `process/binaries.rs`'s `join_deduped`
fallback reads `PATH` through `env::var`, and `runtime/terminals.rs`'s
`default_shell` reads `SHELL`. Both are deliberate; neither is a precedent for a
third.

## Supported build targets

Actual support targets are:

- `aarch64-apple-darwin`
- `x86_64-pc-windows-msvc`
- `x86_64-unknown-linux-gnu`

Standalone, non-publishing scripts verify the library builds and runs headless on
those targets.

`aarch64-unknown-linux-gnu` was a fourth target when this ADR was written — as a
library only, never an application bundle — and was dropped on 2026-08-31 before
its check had ever run. Nothing embeds `hyprlayer-core` on ARM Linux, so the
`cross check` proved a property with no consumer, and it was not free: it ran from
`release-linux-remote.sh` under `set -e` ahead of the x64 bundle build, so an
unprovisioned builder failed the entire Linux release, and provisioning meant a
pinned `cross` install plus a ~1 GB Docker image. `Cross.toml`, the
`--linux-arm64` arm of `scripts/check-rust-libraries.sh`, and the release step went
with it; the rest of that script went too, a day later, once the surviving host
check turned out to be one `cargo check` line. Reinstating the target means
rebuilding all of that, not adding a triple back to this list.

## What we're not doing

- No foreign-language ABI, C API, UniFFI, Swift, Kotlin, or JNI layer.
- No separate core repository.
- No crates.io publishing.
- No broad `Host` or remote-terminal abstraction. This bullet read "No remote daemon,
  broad `Host`, or remote-terminal abstraction" until 2026-09-03, when ADR-0009
  superseded its first third: the one runtime moves into a `hyprlayer-server` process
  reached over a local socket or SSH. The other two stand — the shell is always a
  client, so there is no local/remote branch to abstract, and terminals are not
  abstracted, they are simply on the server.
- No provider or store microcrates.
- No database replacement.
- No `ProjectKey` migration or project-identity redesign.
- No frontend redesign or transcript-reducer port.
- No crate-per-module decomposition.
- No settings-file split or secret synchronization.
- No Linux ARM64 support, as an application bundle or as a library target.
- No source-compatibility promise for the current private/unpublished core API.

## Rationale

Keeping `hyprlayer-models` dependency-light and `hyprlayer-core` free of GUI framework
dependencies lets `hyprlayer-server` run headless on any machine (local or remote over SSH)
and lets E2E scenarios exercise the real runtime directly, while keeping the GPUI desktop
client cleanly layered above `hyprlayer-client`.

## Consequences

- `settings.json`, the SQLite `claude_session_id` column, and the serialized
  `claudeSessionId` wire key are preserved unchanged even though the in-process Rust name
  is `provider_session_id`.
- Every SQLite session-event consumer goes through `core::store::session_event_codec`; raw
  stored question events stay legacy-string encoded for compatibility while runtime and
  client consumers receive canonical typed questions.
- E2E scenarios hold the wire and on-disk compatibility contracts, and `cargo xtask lint`
  checks RPC compatibility against `MIN_SERVER_VERSION`.
- **Runtime migrations run once, and that is a deliberate narrowing.** The ledger at
  `<app_data_dir>/runtime-migrations.json` records each migration on completion and
  never reruns it. A rule that must keep holding is not a migration and does not belong in
  the ledger — it belongs in the service that owns the value, where it can run whenever
  that value is read.
