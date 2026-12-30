# The `hyprlayer-core` runtime library

The supported Rust API for embedding Hyprlayer. It is the
facade ADR-0008 describes: `hyprlayer-models` (dependency-light contracts) →
`hyprlayer-core` (all application logic, exposed through `HyprlayerRuntime`) →
`hyprlayer-server`, with the GPUI desktop (`hyprlayer-client → hyprlayer-ui →
hyprlayer-desktop`) connecting as a client (ADR-0009, ADR-0013).

`hyprlayer-server` is the one complete embedder: `crates/hyprlayer-server/src/lib.rs`
opens, starts and shuts down a runtime on the paths it resolves, and every E2E
scenario drives it. Read it alongside this document as the worked example.

This document describes the surface **as it exists**, which in several places is
not the surface ADR-0008's outline table or the implementation plan sketched. The
tree is right and this document follows the tree.

## The second consumer

`crates/hyprlayer-server` is the first real embedder besides the desktop, and the
reason this facade had to be a facade (ADR-0009). It opens one runtime, holds the
profile lock, and serves it over a Unix socket — a named pipe on Windows — so the
desktop became an RPC client rather than a host. The same binary is reached
remotely as `ssh <host> hyprlayer-server relay`.

What that consumer needed, and therefore what this surface gained:

- **`RuntimeEnvironment::detect` and `RuntimePaths::detect`** (`env.rs`). A standalone
  server resolves its own profile paths, so path resolution lives in core. It is
  the one place core may read `dirs::`/`env::var_os` for those paths, and only an
  embedder at construction time may call it — see ADR-0009 on why that does not
  breach ADR-0008's hermeticity contract, whose subject is what core reads *during
  operations*.
- **An environment overlay.** `RuntimeEnvironment` stopped being fixed at `open()`
  and became a base plus a mutable overlay (`set_env_overlay`/`overlay_env`,
  mirrored by `HyprlayerRuntime::set_env_overlay`). A daemonised server has no
  `SSH_AUTH_SOCK`, so each attaching client sends one and the server merges it over
  `process_env` at every child spawn. Nothing else in core reads the overlay.
- **Four accessors removed, and the methods that replaced them.** `SettingsService`
  no longer exposes `binaries()` or `config()`, `SessionService::launch` returns
  `()` rather than an `Arc<dyn AgentDriver>`, and `opencode_server_if_running` is
  `pub(crate)`. A resolved `PathBuf` or a trait object means nothing to a caller in
  another process, so each leak became a method that does the work where the
  runtime is: `SessionService::{send, respond_permission, answer, interrupt, kill,
  set_model, set_effort, is_live}`, `SettingsService::{set_binary_override,
  redetect_binaries, github_username, default_username, effective_config_for}`, and
  the `WorkstreamService` methods that absorbed `commands/workstreams.rs`'s nine
  `require(BinaryKind::Git|Gh)` bodies.
- **`ProjectService::browse`** — a directory listing on the server's filesystem,
  for a client that cannot open a file dialog on a machine it is not running on.

The rule this produces for anything added later: **a facade method may not hand back
a value that only means something inside the runtime's own process.** A path, a file
descriptor, a trait object and a live handle are all the same mistake. If a caller
in another process could not act on it, the work belongs behind the method.

## Constructing a runtime

Everything the runtime reads is supplied: no `dirs::` fallback, no ambient
`HOME`/`XDG`/cwd read. Two deliberate exceptions, both named in ADR-0008's
*Hermetic construction* section rather than hidden here: `process/binaries.rs`
reads `PATH` as a fallback when resolving a binary, and `runtime/terminals.rs`
reads `SHELL` to pick a default shell.

```rust
use hyprlayer_core::{HyprlayerRuntime, RuntimeEnvironment, RuntimeOptions, RuntimePaths};

let options = RuntimeOptions::new(environment, paths);

let runtime = HyprlayerRuntime::open(options).await?;
runtime.start().await?;
```

### `RuntimeEnvironment`

| Field | Meaning |
|---|---|
| `home_dir: PathBuf` | The home the binary resolver's well-known directories hang off. Never read from the OS. |
| `process_cwd: PathBuf` | The working directory child processes inherit when a call doesn't name one. |
| `process_env: BTreeMap<OsString, OsString>` | The environment PTY terminals and provider CLIs receive. `RuntimeEnvironment::var(key)` is the accessor core itself uses. |

`process_env` is consulted by core for two things in particular: `PATH`, which
seeds the augmented binary search path, and `SHELL`, which `start()`'s
login-shell PATH probe spawns as `$SHELL -lic`. Omitting `SHELL` does not skip
the probe — it falls back to `/bin/zsh`. A headless embedder that does not want
a login shell run should name one that cannot spawn, which is what both the
example and the test do.

### `RuntimePaths`

All thirteen fields are required; there are no defaults.

`hyprlayer_config_file`, `app_config_dir`, `app_data_dir`,
`default_worktree_root`, `default_repos_root`, `opencode_config_file`,
`opencode_auth_file`, `opencode_data_dir`, `claude_config_dir`,
`claude_managed_settings_files`, `codex_home`, `agent_roots`, `download_dir`.

`app_data_dir` is the profile: `hyprlayer.db`, `.runtime.lock`, and
`runtime-migrations.json` live there. `app_config_dir` holds `settings.json`.

### `RuntimeOptions`

```rust
RuntimeOptions::new(environment: RuntimeEnvironment, paths: RuntimePaths) -> Self
RuntimeOptions::with_machine_path(self, read: MachinePath) -> Self
```

`with_machine_path` takes a function that returns the machine's `PATH` as it is
now, because the environment is read once and an installer changes `PATH` later.
The server passes one on Windows, where it reads the registry. While the runtime
is open it calls the function every three seconds and adds new folders to the
search, so it must be quick and start no process.

No other port is injectable in production; every one is fixed at `open`, and the
test-only `RuntimeBuilder` replaces them. The runtime reads no provider
credentials: each provider CLI resolves its own login, and an explicit API key
from Settings is passed to it as an environment variable.

### What hermeticity does and does not promise

**It promises:** `HyprlayerRuntime::open` and every core operation read and
write only under the supplied `RuntimePaths`, the supplied
`RuntimeEnvironment`, and the project/thoughts/worktree roots read back out of
those supplied files, and, for a project's Claude Code memory, a directory
named by an `autoMemoryDirectory` in `claude_managed_settings_files` or
`claude_config_dir/settings.json`, which `WorkstreamService::project_memory`
reads and `save_project_memory_file` writes. Core does not call
`dirs::home_dir`, does not read `HOME`/`XDG`/`PATH` from the process, and does
not call `std::env::current_dir`.

**It does not promise anything about child processes.** Hermeticity constrains
core's *own* reads, never what a child inherits. PTY terminals, provider CLIs,
and `git` receive the desktop environment on purpose, with only `PATH` swapped
for the augmented one, so a user's shell keeps `SSH_AUTH_SOCK`, locale, and
custom variables. Two specific
consequences worth knowing before you write a test that asserts against ambient
state:

- `HyprCli::command` (`crates/hyprlayer-core/src/hyprcli.rs`) sets only `PATH`
  on the child. A hyprlayer-CLI child therefore inherits the *calling process's*
  environment, not `RuntimeEnvironment::process_env`. Threading `process_env`
  through every spawn is deliberately not done — it would reach `Exec`, the PTY
  layer, and every driver.
- `start()` will shell the CLI exactly once, through
  `migrate_config_if_needed`, and only when the supplied
  `hyprlayer_config_file` parses as needing migration. A schema-current config
  (`{"version": 4}` is enough) keeps that path unreached.

So an assertion of the form "nothing outside the supplied paths changed" is an
assertion about core's own writes, and a scenario that makes one scopes it that
way and says so at the call site.

### The profile lock

`open` takes an exclusive `fs4` lock on `<app_data_dir>/.runtime.lock` and holds
the file for the runtime's lifetime. A second `open` against the same profile —
from this process or another — returns `CoreError::RuntimeInUse { path }`
(`code() == "runtime_in_use"`) **without mutating anything**. The lock is
released when the `Arc<HyprlayerRuntime>` is dropped, not when `shutdown()`
returns; a runtime you have shut down but still hold still owns its profile.

## Lifecycle

```rust
impl HyprlayerRuntime {
    pub async fn open(options: RuntimeOptions) -> Result<Arc<Self>>;
    pub async fn start(self: &Arc<Self>) -> Result<()>;
    pub fn set_foreground(&self, foreground: bool);
    pub fn subscribe(&self) -> broadcast::Receiver<RuntimeEvent>;
    pub fn worktree_root(&self) -> &Path;
    pub async fn shutdown(&self) -> ShutdownReport;
    pub fn shutdown_now(&self);
    pub async fn migrate_config_if_needed(&self) -> bool;
    pub async fn rebuild_thoughts_index(&self);
}
```

`open` acquires the profile lock, applies pending runtime migrations, opens the
database, and clears orphan PIDs left by a prior run. It starts no background
work.

`start` is one-shot: a second call returns `CoreError::RuntimeAlreadyStarted`,
and a call after shutdown returns `CoreError::RuntimeStopped`. It spawns four
tracked tasks — a startup task (login-shell PATH enrichment, config migration
if needed, thoughts index rescan), the config-file poll loop, the PR watcher,
and the hourly archive sweep. Service methods check the same state: calling one on a stopped runtime
returns `CoreError::RuntimeStopped`.

`shutdown` is idempotent and safe to call concurrently. Exactly one caller runs
the teardown; everyone else waits for it and receives a clone of the same
`ShutdownReport { elapsed, forced_process_count, task_failures }`. Teardown
stops each tracked task with a 2s budget inside a 10s overall deadline, aborting
what is left, then kills terminals, sessions, and the OpenCode server.

`shutdown_now` is the synchronous fallback for a non-async exit hook. It runs
its kill step at most once and does not block; a later async `shutdown` still
runs in full.

`set_foreground` feeds the PR watcher's cadence. A headless embedder that never
calls it stays in the foreground-cadence default.

## Events

`subscribe()` returns a `tokio::sync::broadcast::Receiver<RuntimeEvent>` with a
256-slot buffer. A subscriber only sees events sent after it subscribed, so
subscribe before the call whose event you want to observe; a slow subscriber
lags and receives `RecvError::Lagged`.

`RuntimeEvent` (defined in `hyprlayer-models`, re-exported at
`hyprlayer_core::RuntimeEvent`) has these variants, among others:

| Variant | Payload |
|---|---|
| `ConfigChanged` | — |
| `BinariesChanged` | — |
| `ThoughtsIndexUpdated` | `update: ThoughtsIndexUpdateKind`, `ids: Vec<String>` |
| `ProjectsChanged` | — |
| `PrStatusChanged` | `workstream_id` |
| `WorktreeChanged` | `workstream_id` |
| `WorkstreamBranchChanged` | `workstream_id`, `branch`, `previous` |
| `SessionLifecycle` | `session_id`, `workstream_id`, `state: SessionState` |
| `ScriptRunChanged` | `workstream_id`, `kind: ScriptKind`, `phase: RunPhase`, `exit_code: Option<i32>`, `port: Option<u16>` |
| `ProjectCreateProgress` | `op_id`, `step: CreateStep`, `status: StepStatus`, `detail: Option<String>` |
| `DocStateChanged` | `ids: Vec<String>`, `change: DocStateChange` |
| `AccountChanged` | — |
| `PtyAgentChanged` | `terminal_id`, `workstream_id`, `engine_id`, `state: PtyAgentState`, `provider_session_id`, `activity`, `last_reply` (all three `Option<String>`) |

`ThoughtsIndexUpdateKind` is `Updated | Removed | Rescanned`. `DocStateChange` is `Read | Agent`; `Agent` also follows `attach_doc`, so a workstream's doc list re-reads. Read state never rides `ThoughtsIndexUpdated`, which clients treat as a write.

## Services

Twenty handles, each borrowed from the runtime for the duration of one call:

```rust
runtime.settings()   runtime.providers()  runtime.sessions()   runtime.projects()
runtime.library()    runtime.agents()     runtime.prompts()    runtime.workstreams()
runtime.attachments() runtime.terminals() runtime.scripts()    runtime.reviews()
runtime.skills()     runtime.account()    runtime.goals()      runtime.agent_control()
runtime.pty_controls() runtime.avatars() runtime.setup()       runtime.merge_lines()
```

Each handle's operational request/result types live in that service's module and
are supported alongside it: `hyprlayer_core::runtime::{settings_service,
providers, sessions, projects, library, agents, prompts, workstreams,
attachments, terminals, scripts, reviews, skills, account, goals, agent_control,
agent_control::pty_controls, avatars, setup, merge_line}`. The handles
themselves are also re-exported at the crate root.

Every method takes `&self` and returns `Result<T>` unless shown otherwise.

### `SettingsService`

| Method | Returns |
|---|---|
| `get()` | `AppSettings` (not a `Result`) |
| `set(AppSettings)` | `()` |
| `update(impl FnOnce(&mut AppSettings))` | `AppSettings` |
| `detect_tool_install_methods()` | `Vec<ToolInstallMethods>` (not a `Result`) |
| `install_tool(BinaryKind, CliInstallMethodId)` | `BinaryStatus` |
| `binaries()` | `Arc<BinaryResolver>` (sync) |
| `config()` | `Arc<ConfigService>` (sync) |

`detect_tool_install_methods()` says how Git, Claude Code, Codex, Antigravity and
OpenCode can each be installed here, and asks each package manager once.
`install_tool` runs one of those ways and refuses anything else, including the
ones marked `in_terminal`. It judges by the tool it then finds and runs, not by
the installer's exit code. Apple's developer tools are the exception: their
installer only opens a window, so the returned status can still say `Missing`.

Without Developer Mode, winget installs Codex with no `codex` command. After a
winget install, `install_tool` writes `codex.cmd` and `codex` beside the real
program, unless `codex` already runs in a new terminal. For a Codex someone
installed with winget themselves, the same call writes only those two files. It
never replaces a file Hyprlayer didn't write, and `ToolHasNoCommand` says when
the command still doesn't run. Hyprlayer always starts the `.exe`.

`binaries()` and `config()` hand back the concrete component rather than a
DTO-shaped operation. They are deliberate desktop carve-outs, not compat
scaffolding: CLI self-update, the login-shell probe, the OpenCode installer, the
`git`/`gh` gating in workstream commands, and `effective_for`'s thoughts-config
read all need the component itself. They are the one place the facade hands out
an internal type, and they are supported for that reason.

### `ProviderService`

`claude_auth_status()`, `claude_probe()`, `codex_probe()`,
`codex_login_with_api_key(String)`, `codex_logout()`,
`ollama_status()`, `ollama_set_endpoint(Option<String>)`,
`ollama_set_selected_models(Vec<String>)`, `ollama_set_default_model(Option<String>)`,
`generate_title_claude(&str, &str)`, `generate_title_codex(&str, &str)`,
`generate_title_opencode(&str, &str)`, `opencode_server()`,
`opencode_server_if_running()`, `invalidate_opencode_server()`,
`opencode_catalog(bool)`, `opencode_auth_list()`,
`opencode_set_provider_key(&str, &str)`, `opencode_remove_provider(&str)`,
`opencode_set_default_model(Option<String>)`, `opencode_sign_in_methods()`,
`opencode_begin_sign_in(&str, &str)`, `opencode_sign_in_status(&str, &str)`,
`opencode_complete_sign_in(&str, &str, &str)`, `opencode_cancel_sign_in(&str, &str)`.

Network calls go through the internal `ProviderHttp` port, which GETs and
form-POSTs to `String` and GETs to bytes; the desktop shell has no HTTP client
of its own.

OpenCode means OpenCode 2 (`@opencode/cli` 2.4 or later); `opencode_server()`
refuses an older, unparseable or OpenCode 1 binary before it spawns one
(`opencode_unsupported`). The OpenCode key and default-model methods edit
`RuntimePaths::opencode_auth_file` and `opencode_config_file`. Setting or removing a
key invalidates the cached `opencode serve`, which copies `auth.json`'s API keys into
its own credential store (`/api/credential`) only when it spawns; a v1 sign-in in
`auth.json` cannot be copied and lists with a remedy. A sign-in runs on that server
(`/api/integration/:id/connect/oauth`), so its credential stays in the server's data
dir; `opencode-sign-ins.json` under the app data dir records which providers it
holds. A malformed `auth.json` fails the call instead of being overwritten.

### `SessionService`

| Method | Returns |
|---|---|
| `get(&str)` | `Option<Session>` |
| `list(&str)` (workstream id) | `Vec<Session>` |
| `list_active()` | `Vec<ActiveSession>` |
| `list_active_ids()` | `Vec<String>` (not a `Result`) |
| `log(&str)` | `Vec<SessionLogEntry>` |
| `log_after(&str, epoch: u64, after_seq: Option<i64>)` | `Vec<SessionLogEntry>` |
| `attach(&str)` | `SessionAttachment` |
| `prepare_start(StartStageSessionRequest)` | `StartedStageSession` |
| `prepare_start_with(StartStageSessionRequest, SessionLineage)` | `StartedStageSession` (records `origin` and `parent_session_id`) |
| `launch(LaunchSessionParams)` | `Arc<dyn AgentDriver>` |
| `launch_and_converse(LaunchAndConverseParams, Option<ClientRef>)` | `()` |
| `rewind(RewindSessionRequest)` | `RewindSessionOutcome` |
| `kill_and_await_exit(&str)` | `()` (not a `Result`) |
| `live_driver(&str)` | `Option<Arc<dyn AgentDriver>>` (not a `Result`) |
| `permission_mode(&str)` | `Option<PermissionMode>` (not a `Result`) |
| `op_lock(&str)` | `Arc<tokio::sync::Mutex<()>>` (not a `Result`) |
| `send(&str, &str, &[String], Option<&str>, Option<&str>, SendContext)` | `()` |
| `list_turns(&str, LogCursor, u32, Option<&str>)` | `SessionTurns` |
| `revs(&[String], Option<&str>)` | `Vec<SessionRev>` |

`SessionAttachment { replay: Vec<SessionLogEntry>, live: LiveReceiver, rev: u64 }`
delivers durable replay plus a bounded live stream (512 slots plus a reserved
terminal slot); a consumer too slow for it is detached with a lag cursor and
recovers history through `log_after`. `live.recv()` yields events and
`live.recv_item()` yields `SessionStreamItem`s; `rev` is the session's rev at
attach.

Sending a message, answering a question, and resolving a permission go through
`send`, `respond_permission` and `answer` on the service. Only `send` takes the
session's `op_lock`; it also checks `SendContext.base_rev` against other
authors' turns and refuses a stale one with `stale_transcript`. Sent mid-turn,
the message reaches the harness at once and the driver echoes its `UserMessage`
when the harness takes it in at its next step; `cancel_queued_message` withdraws
one still waiting.

### `ProjectService`

`bootstrap()`, `find(&str)`, `source_of(&str)`, `inspect_repo_path(&str)` (sync),
`inspect(&str)`, `import_repository(ImportRepositoryRequest)`,
`import_folder(ImportFolderRequest)`, `clone(CloneProjectRequest)`,
`create(CreateProjectRequest)`, `github_owners()`,
`publish(PublishProjectRequest)`, `recent_repos()`,
`remove(&str, delete_files: bool)`, `reorder(Vec<String>)`, `profiles()`,
`create_profile(&str, Option<String>)`, `sync_thoughts(SyncThoughtsRequest)`,
`backend_health(&str)`, `worktree_files(&str)`,
`set_worktree_files(&str, Vec<String>)`, `check_worktree_files(&str)`,
`ai_status()`, `probe_default_thoughts()` (sync),
`run_onboarding(RunOnboardingRequest)`, `set_icon(&str, ProjectIcon)`,
`upload_icon(&str, &str)`, `icon_image(&str)`.

`find` returns `Ok(None)` for an unregistered path rather than an error.
`import_folder` is the cheapest useful mutation in the whole facade — filesystem
classification plus two database statements, no CLI and no network — which is
why both headless proofs use it. `remove(path, delete_files: true)` deletes the
registered project directory.

A project's `ProjectIcon` is stored as JSON in `projects.icon`; anything unreadable is
`Owner`. `set_icon` takes every kind but `Image`, which only `upload_icon` sets: it takes
a base64 PNG or JPEG of up to 4 MiB, decodes it under the session images' decode budget,
crops the centre square to 128 × 128 and stores the PNG under
`RuntimePaths::app_data_dir/project-icons/<sha256>.png`. Every icon change and every
`remove` deletes the stored images no project names. `icon_image` reads the current one,
256 KiB at most.

### `LibraryService`

`resolve_path(&str)` (sync), `query(ThoughtQuery)`, `counts(Option<String>, ThoughtQuery)`,
`get(&str)`, `save(&str, String, base_mtime_ms: f64)`,
`patch_frontmatter(&str, FmPatch, f64)`, `save_parts(&str, String, FrontmatterEdit, f64)`,
`resolve_related(&str, Vec<String>)`, `create(CreateDocumentRequest)`,
`mark_read(&str)`, `mark_unread(&str)`, `thoughts_git_status(&str)`.

The `base_mtime_ms` argument on `save`, `patch_frontmatter` and `save_parts` is the
optimistic concurrency token: a stale value fails the write rather than clobbering
it. `save_parts` writes nothing when the composed bytes equal the file, and a
malformed block changes only through `FrontmatterEdit::Raw`. The `doc_round_trip`
E2E scenario is its headless integration test; it drives the facade through the
real server without a webview.

### `AgentService`

`list(Option<String>)`, `save(AgentFile)`, `delete(String)`,
`new_file_path(String, String, Option<String>)`, `context_files(Option<String>)`,
`mcp_servers(Option<String>)`, `skills(Option<String>)`,
`harness_counts()`, `export(AgentFile, AgentOverlay)`, `bundle_status()`, `update_bundle()`,
`bundle_versions()`, `repair_bundle()`, `replace_edited(&[String])`,
`reinstall_anyway()`, `install_bundle_version(Option<String>)`.

The `Option<String>` in most positions is a project path; `None` means the
user-global scope. `harness_counts()` counts each `ai status` platform's `agents/`
files (`.md`; `.toml` for codex) and `skills/*/SKILL.md` dirs on the server host;
`agent_files` is its headless test.

`repair_bundle()` never moves or deletes a person's file. When the CLI can't link
everything, `BundleInstall.conflicts` lists what is in the way.

`update_bundle()`, `repair_bundle()`, `install_bundle_version()` and
`SetupService::resolve_agent_conflicts()` fail with `AgentFilesEdited` while an
installed agent file may have been edited, because each would replace it.
`replace_edited(seen)` goes ahead once `seen` names every one of them, so pass
the files the person was shown. The CLI saves a copy first. Older CLIs than
1.6.6 don't report edits.

When a CLI from 1.6.6 on can't say what was edited, those calls fail with
`AgentFilesUnchecked` instead of going ahead. `reinstall_anyway()` is the
person's deliberate way past that, and it still refuses with `AgentFilesEdited`
when the check works and lists files.

### `SetupService`

`status()`, `check_thoughts_location(&str)`,
`resolve_agent_conflicts(&[String], &[String], bool)`.

While the CLI is being updated, `status()`, `resolve_agent_conflicts()` and the
calls above that link agent files fail with `CliUpdating` after two seconds. Read
again on `BinariesChanged`. Installs wait for the update instead.

`agents_error` is set when the CLI was asked about the agents and couldn't
answer. `linked`, `conflicts` and `edited` say nothing then.

`status()` says in one `SetupStatus` which tools are found, which agents are
linked, what the Lead needs and whether the thoughts folder can be used. It only
reads. A CLI older than 1.6.6 isn't asked about agents while it has no config,
because asking would install them, so they count as not linked. With a config,
that CLI may first repair its links or download the agent files, as it does for
every call. `needs_command` is true for a Codex that is installed but doesn't run
as `codex` in a new terminal; `install_tool` with winget fixes it. An agent is also not linked while one of its `conflicts` has
`kept: false`. With `agent_files_current` true, an agent that isn't linked and
lists no conflict or edit has no known reason, such as a file another program has
locked: read the status again instead of offering to install. `edited` lists the files that may have been changed, or
added to an installed skill, whether or not the agent is linked. A file another
program has locked is listed too, so say "may have been edited". It is `None`
when the CLI doesn't say, as before 1.6.6, and an empty list doesn't prove that
nothing was changed. While `edited` isn't empty, empty `conflicts` don't mean
there are none: read the status again once the files are saved or released. All four are not
linked, with no conflicts, until the agent files have been downloaded.

`check_thoughts_location` returns `None` when projects can link to the folder.
On Windows it can answer `NeedsDeveloperMode`; to find out, it makes a link in
the temporary folder and removes it. `run_onboarding` makes the same check.

`resolve_agent_conflicts(replace, keep, backup)` takes the paths as `conflicts`
gave them and needs CLI 1.6.6. It applies all of them or none. When the
installed agent files are missing, edited or unreadable it changes nothing and
fails with `AgentFilesNeedReinstall`: call `repair_bundle()` first.

### `SkillService`

`list(Option<String>)`, `read_file(Option<String>, String)`,
`read_asset(Option<String>, String, String)`,
`preview_install(Option<String>, SkillSourceInput)`,
`install(Option<String>, String, SkillScope, Vec<SkillTarget>)`,
`remove(Option<String>, SkillScope, String)`, `search(String)`,
`leaderboard(SkillsShView, u32)`, `search_owner(String, String)`,
`lock_status(Option<String>)`, `check_updates(Option<String>)`,
`preview_update(Option<String>, SkillScope, String)`,
`restore(Option<String>, SkillScope)`, `list_skillfish_candidates(Option<String>)`.

`None` is user-global. `list` returns one row per real skill folder, carrying
`targets` (`claude`, `agents`) and `installed`; links to one folder from
`.claude/skills` and `.agents/skills` collapse. The Claude user root follows
`CLAUDE_CONFIG_DIR`. `read_file` refuses a path outside the skill roots, or not a
`SKILL.md`, with `invalid_path`. `read_asset` reads a file inside a listed skill's folder
and refuses anything whose canonical path leaves it; a binary or over-1 MiB file comes back
with `text: None`. `install` with no targets refuses with `skill_targets_empty`. `leaderboard` reads one 200-row page of the
skills.sh All time list from `/api/skills/{view}/{page}` (`trending` and `hot` stay on `SkillsShView` for older clients and surface skills.sh's refusal as `skill_source_refused`); rows carry `isOfficial` when set and rows whose source isn't `owner/repo` drop out, as in `search`. `search_owner` validates the GitHub owner name (`skill_owner_invalid` if malformed) and queries `/api/search?q=...&owner=...&limit=200` (using the owner name as `q` when `query` is empty), keeping only rows for that owner. `preview_install` stages a GitHub skill
and returns its files, trust flags and conflicts; `install` commits the staged files
after re-verifying their hash, and consumes the token. `name` on `remove` is the folder
name. `search` queries skills.sh (a query under 2 characters returns `[]` with no request);
`preview_install` also takes a `SkillsSh` pick. Writes serialize per scope, and refusals
use the `skill_*` codes. `lock_status` is local; `check_updates` runs one `ls-remote` per
repo, and only a branch ref can report an update (tags and SHAs are pinned).
`preview_update` returns a preview with a change summary whose token installs as a replace
(the lock's scope and targets win). `restore` refetches missing stores and re-creates
missing links; changed content comes back as `needsApproval` with a preview. Candidates
come from a read-only `skillfish.json`. The
`skill_sources` E2E scenario is its headless integration test.

### `AccountService`

`status()`, `finish_sign_in(&str, &str)` and `sign_out()` return `AccountStatus`
(`signedOut`, or `signedIn` with `name` and `email`); `start_sign_in(u16)` returns
`SignInStart { state, logout_url, authorize_url }` for the browser leg.

The port is a loopback the caller bound with `account::loopback::Loopback` on the
machine running the browser; the PKCE verifier stays in the runtime (ADR-0011).
`finish_sign_in` takes the pending attempt only on an exact `state`, once: a mismatch
is `account_sign_in_stale` and leaves the attempt in place. Success writes
`<app_config_dir>/account.json` (0600 on unix) and sends `AccountChanged`, as does a
`sign_out` that removed a file. A file from the other Cognito pool reads as signed out
and is left alone. `status()` may refresh a stale token and re-check the session, but
never waits behind a refresh in flight: it answers from the last status then. A stored
session is also refreshed at runtime start and every hour; only `invalid_grant` signs out, and
`sign_out` revokes the refresh token best-effort (ADR-0011). The `account_sign_in` E2E
scenario is its headless integration test.

### `PromptService`

`list()`, `preview_import(PromptImportRequest)`,
`apply_import(PromptImportDecision)`, `export(PromptExportRequest)`.

Preview-then-apply is two calls on purpose: the preview reports conflicts, the
decision resolves them.

### `WorkstreamService`

`find(&str)`, `list(ListWorkstreamsRequest)`, `list_all()`, `list_archived()`,
`list_archived_details()`, `refresh_archived()`, `keep_archived(&str)`,
`purge_archived(Vec<String>)`, `sweep_expired_archives()`,
`documents(WorkstreamDocumentsRequest)`, `attach_doc(&str, &str, role: &str)`,
`set_base_branch(&str, &str)`,
`set_pr(&str, Option<u32>)`, `adopt_head_branches(Vec<HeadBranchObservation>)`,
`watch(Option<String>)`, `git_status(WorkstreamGitStatusRequest)`,
`pr_status(WorkstreamPrStatusRequest)`, `rename(RenameWorkstreamRequest)`,
`update(UpdateWorkstreamRequest)`, `create(CreateWorkstreamRequest)`,
`archive(ArchiveWorkstreamRequest)`, `restore(RestoreWorkstreamRequest)`,
`purge(PurgeWorkstreamRequest)`,
`reprovision(ReprovisionWorkstreamRequest)`, `project_memory(&str)`,
`save_project_memory_file(&str, &str, String, base_mtime_ms: f64)`.

`find` returns `CoreError::WorkstreamNotFound` rather than `Ok(None)` — unlike
`ProjectService::find`. Create/archive/restore/purge run under a per-project
lock and roll back on failure.

Archives are purged 30 days after archiving unless kept (`workstream_archives`).
A rebuilt record is never due sooner than seven days out, the length of the
client's warning. `list_archived_details` reads only the database: sizes and
dirty/unpushed counts are scanned once at archive time, and `refresh_archived`
scans what never was and asks `gh` about unknown or open PRs, each at most every
15 minutes. The sweep purges like `purge` but never deletes a remote branch and
deletes the local one only with `git branch -d`, so it can lose uncommitted
files, never commits. `restore` with a `target` rewrites the workstream's path
and its sessions' `cwd` in the unarchive transaction, then copies each Claude
transcript to the new path's project key for `--resume`. The `gpui_archive` E2E
scenario drives them through the desktop.

`project_memory` resolves the workstream's project to Claude Code's auto-memory
directory. That is `claude_config_dir/projects/<key>/memory`, or an
`autoMemoryDirectory` read from `claude_managed_settings_files` and then
`claude_config_dir/settings.json`. It lists the directory's `*.md` files with
`MEMORY.md` first and returns an empty listing when the directory is missing.

The key encoding and the index bounds are ported from Claude Code. They were
verified against 2.1.252, 2.1.258, 2.1.270, 2.1.273 and 2.1.274, whose builds
carry the same logic but not byte-identical code. There is no runtime version
gate.

`keyCheck` compares the key against where the workstream's latest Claude
session wrote its transcript. It is `mismatch`, with no files, when a Claude
Code release has moved its project directories.

`save_project_memory_file` takes a file name, not a path. It only overwrites an
existing regular `*.md` file in the project's memory directory and refuses a
symlink, and `base_mtime_ms` is the same optimistic-concurrency token as
`LibraryService::save`.

### `ReviewService`

`get(&str)`, `set_viewed(SetReviewFileViewedRequest)`,
`add_comment(AddReviewCommentRequest)`, `edit_comment(&str, &str, &str)`,
`delete_comment(&str, &str)`, `resolve_comment(&str, &str, bool)`,
`resolve_note(&str, &str, bool)`, `submit(SubmitReviewRequest)`,
`mark_delivered(&str, u32)`. The first `&str` is always the workstream id.

One review per workstream, created by the first call that needs it. `get` diffs
the branch against its merge-base with the base branch, uncommitted work
included. A file reads as viewed while its content hash still matches the one it
was viewed at. Each comment is re-anchored on read: its line moves with the text
it was left on, searched within 50 lines of where it was, and `current_line` is
`None` once that text is gone. The base side is read from the merge-base, at a
rename's old path.

A reply is placed on its parent's line, whatever the request says. Edit and
delete refuse a comment that is sending or sent (`review_comment_locked`), and a
comment or note id from another workstream's review is not found. Every mutation
sends `RuntimeEvent::ReviewChanged`; `get` sends nothing, though it may create
the review.

`submit` records a round. Comment and Approve save the pending comments on it.
Request changes moves every unsent comment to sending and returns the message
(`review/message.rs`) for the caller to deliver; `mark_delivered` then marks them
sent. Until then the round refuses the next submit (`review_round_undelivered`).
After a delivered round, `changed_since_round` lists the files whose content
differs from the round's snapshot, and a sent comment in one of them is
`addressed` once its line or the lines around it changed. The `review_lifecycle`
E2E scenario is their headless test.

### `GoalService`

`start(StartGoalRequest, Option<ClientRef>)`, `start_with(StartGoalRequest,
Option<ClientRef>, SessionLineage)` (what a `NewSession` target's row records; `start` uses
origin `goal`), `pause(&str)`, `resume(&str)`,
`stop(&str)`, `update(&str, GoalPatch)`, `get(&str)` and
`list(Option<&str>, active_only: bool)`. The `&str` is a goal id; `list` filters by an
optional workstream id. The first five return the `Goal`, `get` a `GoalDetail` (the
goal and its iterations, oldest first), and `list` the goals newest first.

A goal is a condition, a work prompt, checks and limits attached to one session. The
server sends an iteration into that session, runs the checks, and either sends the next
iteration with the failed checks as feedback or ends the goal. `start` takes a
`GoalTarget`: an existing `Session`, or a `NewSession`, which first launches a General,
Research or Implement session. A session has one running or paused goal at most
(`goal_active`); a partial unique index decides a race between two starts. The caller's
`ClientRef` signs every iteration's message and stays on it after that client leaves.

A spec the server cannot run is refused as `goal_invalid` before anything is written:
it needs a Command check (the other kinds are refused), a command and a timeout of a
second or more, a directory (if any) inside the worktree, 1 to 200 iterations, 60 seconds to 48 hours of active time, and a spend
limit (dollars on Claude and OpenCode, tokens on Codex). Spend is recorded on the goal
but not yet enforced.

Each running goal has one driver task (`runtime/sessions/goal_loop.rs`), spawned by
`start` and `resume`; `shutdown` stops it before it kills any harness. An iteration is
one turn, sent through `SessionService::send_app_turn` under the prompt name
`hyprlayer:goal`. It ends at the turn's own echoed message, a `TurnDone` and two quiet
seconds, so a Stop-hook loop inside the turn is still one iteration. The runner then
runs the Command checks in the workstream's worktree, or the directory under it a check
names (a missing one fails the check by name), each in its own process group with
bounded output, and decides. The goal is `met` when every check passes. It is
exhausted at the iteration or active-time limit, and failed as `stalled` after three
iterations in a row that leave the same diff, HEAD and failure. It pauses when a line of
the agent's last text starts `NEEDS-HUMAN:`, after two failed turns, when the harness
exits unexpectedly, or when asked. The goal is stored in `goals`, each iteration with
its check results in `goal_iterations`.

`pause` waits for the iteration and its checks (step `pausing`). `stop` interrupts the
turn (step `stopping`) and kills the harness if it ignores the interrupt for ten
seconds. `resume` runs a paused goal again, and an exhausted one whose limit `update`
has raised. `update` changes the condition, work prompt, checks or limits at the
runner's next boundary and leaves the running iteration alone. Interrupting the session
pauses its running goal, killing the session ends the goal as `session_ended`, and
archiving the workstream ends it as `workstream_archived`. Archiving or deleting a
session with a live goal is refused as `goal_active`. Opening the runtime reaps the
harness a previous run left behind for a running or paused goal, then resumes the running
ones once the first client's environment overlay arrives (at most 30 s): the cut-off
iteration closes as `cut_off`, or the checks re-run if the goal went down checking. More
than three restarts without a finished iteration pause the goal as `restart_loop`. The
other codes are `goal_not_found`, `goal_invalid` and `goal_finished`.

Every status, step or iteration change sends `RuntimeEvent::GoalChanged`. The server
forwards it only to connections that announced `GoalChanged`, watching the session or
not; a `subscribe()` receiver hears every one. While a goal is running or paused its
session carries a `GoalBrief` in `Session.goal`; an ended goal is read with `get`. The
`goal_met` and `goal_server_restart` E2E scenarios are its headless tests, and
`verify-goal-runners` models the runner protocol.

### `MergeLineService`

`list(&str)` by project, `preview(&str)`, `join(&str, MergePlace, Option<MergeMethod>,
StartedBy)`, `move_entry(&str, MergePlace)` and `take_out(&str)` by workstream,
`approve(project, target, MergeApproval)`, `resume(project, target, Option<MergeApproval>)`,
`resume_for_lead(project, target, &AgentIdentity)`,
`method(&str)` and
`set_method(&str, MergeMethod)`.

A merge queue holds the pull requests of one project that wait to merge into one target
branch of one repository. The repository comes from the first pull request's address, every `gh` call names it,
and one from another repository is refused as `merge_other_repository`. Names don't say
where a remote leads (a rename, an ssh alias, git's own settings), so the runner tries the project's remotes, best guess
first, and uses the one whose target branch is at the commit GitHub gives for the pull requests' repository. When none
is, it looks again a few times, since a push can land between the two reads. Then the queue is `held` with `no_remote`
and says what differs, and nothing is tested or merged until a retry finds them equal. `store/merge_lines.rs` keeps each as one JSON row, and every change is one
transaction followed by a `MergeLineChanged`. `merge_line/` holds the transitions as pure
functions; `runtime/merge_line/runner.rs` has the one task that drives a queue, from the first
join until nothing is left in it. `verify-merge-line` models it.

The runner combines up to eight entries from the front with the newest target, each the way
it will merge (`merge.method`: `squash`, `merge` or `rebase` in `.hyprlayer/settings.toml`, squash
by default, or per entry). It does so in a checkout of its own under
`<app data>/merge-lines/`, never in a user's worktree, and removes it when the queue is done.
There it runs the project's check command (`check` beside the other scripts) on the whole. A failure is
narrowed down by running ever closer prefixes; the entry that breaks the group goes out
with the end of the output. The check has `HL_WORKTREE_PATH`, `HL_BRANCH` (the target) and
`HL_PROJECT_PATH`, gets the untracked files `worktree.copy` names (a tracked one is always the version under test, and nothing is copied through a link in the checkout), has no setup script run for it, and may take an hour.
When it ends, or the server shuts down, so does everything still in its session (on Windows, its job).
Without a check command, a clean combination and the pull requests' own checks decide.

A pull request with a failing or cancelled GitHub check, required or not, is held as `checks_failing` with or without a
check command. Only a check's newest run counts; skipped, neutral and stale ones pass, and one that ended in a way the app doesn't know fails. Every page of its checks is read; while one can't be, the queue is held and
merges nothing. The held one keeps its place, the
ones stacked on it wait, and the others pass it. A group it was in is void, and the rest is tested without it. It goes on
once no check fails and none still runs, on the same commit or a new one; meanwhile it reads as waiting, with
`github_checks_pending`. A waiting one's `place` counts only those that aren't held, so it has no gaps. A new commit without checks counts as checked after a minute. `detail` has the names, one per
line. With a check command, checks that still run don't hold a pull request the queue never saw a failing check on; without one they do.
One that is out for another reason, such as a draft, comes back held once only the failing check is left.

A group that passed merges by itself when the project's Lead runs in bypass and every commit
in it was pushed by the signed-in GitHub user. Otherwise it waits for `approve`, whose token
names the exact commits and the final tree. Each merge is one `gh pr merge` pinned with
`--match-head-commit`, saved before it is asked for, and settled by reading the pull request
back.

**A push to the target in the last moment can't be ruled out from outside GitHub.** `gh` pins
the pull request's commit, not the target, so a push that lands between the runner's last
fetch and GitHub's merge gives a tree nobody checked. The runner sees that from the merge
commit's tree, merges nothing more, and runs the check on the target as it now is. If it passes the queue goes
on by itself; if it fails the queue stops as `target_fails`. Only GitHub's merge queue closes that
moment, and a target that uses one is refused as `merge_github_queue`.

Two more gaps are of the same kind. Somebody can change a pull request's base in the seconds between the
last look and the merge; GitHub has no pin for that either, and the queue stops afterwards as `target_changed`.
And two hosts with a clone each can run a queue for the same repository: neither sees the other's lock, so each sees the
other's merges as pushes to the target, and tests again.

**Only the user decides what the check runs.** `.hyprlayer/settings.toml` is a tracked file, so a merged pull
request or an agent can change it. The server keeps the command the user approved per project (`merge_checks`):
`set_scripts` approves what it saves. While the file holds another command, or none, the queue stops as
`check_changed` with the new command as its detail; nothing runs, merges or changes a pull request's base. When the
file changes again, the stop shows the newer command with a new `approval`. `resume` takes that `approval` and approves
that command only, and only while the file still holds it; else it fails as `merge_approval_outdated`. A check
starts only if its command is still the approved one once the checkout is ready, and its verdict counts only if it still
is when that is saved. A group remembers the check it passed with, and is tested again if that changes.

**The Lead can start its own queue again**, with `merge_line_resume`, beside `merge_line` (which gives the reason for a
stop), `merge_line_join`, `merge_line_move` and `merge_line_take_out`. Only the project's sitting Lead may, and only
while it runs in bypass. It passes no approval, and is refused while the file holds another command than the approved
one, whatever the queue stopped for; that is decided under the lock that holds the check still, in the transaction that
starts the queue.

| Stop | The Lead's resume |
|---|---|
| `target_fails` | the check runs on the target, or on a new group, again; nothing merges until it passes |
| `check_broken` | the check runs again |
| `check_changed` | refused: starting the queue approves the command |
| `target_changed` | refused: the stop is the only sign that a pull request merged into another branch |
| `github_queue` | refused: the queue would stop again at once, and goes on by itself once GitHub's merge queue is off |

A branch rule that a pull request must be up to date before it merges leaves room for one at
a time: after each merge the next is `behind` until its branch has the target merged in.

An entry that went out comes back at the end once its head changes, or, when GitHub was what
blocked it, once the reason is gone. One held for its checks never went out. When GitHub doesn't say why it refused, the runner also
tries again after an hour, then after ever longer waits up to 32 hours.

### `AttachmentService`

`import(ImportAttachmentRequest)` and `save(SaveAttachmentRequest)`, both
returning `AttachmentPath` (an alias for `PathBuf`). Both write under the
workstream's `.hyprlayer/attachments/` and reject a path that escapes it. There
is no removal method: dropping an attachment from a draft is a client-side
concern and cannot delete a file.

### `AvatarService`

`get(&str, u32)` returns `Option<Avatar>` (its `AvatarFormat` and bytes) for a
GitHub owner at one of a fixed set of sizes. The owner is validated against what
a GitHub login may be (`valid_owner`); `github_owner` parses one out of a project
origin the way the webview's `githubOwner` does. Only `https://github.com/<owner>.png`
is ever fetched, never a URL a caller supplies. Hits are cached in memory and under
`RuntimePaths::app_data_dir`, 128 at most, for about a week (a disk hit restarts the
memory window, so staleness can reach roughly two); a miss is remembered in memory for
ten minutes so an outage is not re-fetched per repaint.

`HYPRLAYER_AVATAR_BASE_URL` replaces `https://github.com` as the host fetched from,
for a test with no internet. Like ADR-0011's Cloud knobs its reader is compiled into
debug builds only, it is read through `RuntimeEnvironment::var`, it accepts `https://`
or loopback `http://` with a trailing `/` trimmed, and it warns once when set.

### `TerminalService`

`open(OpenTerminalRequest)`, `attach(AttachTerminalRequest)` (returns
`Option<AttachedTerminal>` — `None` when the terminal is gone; with an `offset`
the ring still holds, `resumed` and a reader from there, else the scrollback. The
chunks' offsets are authoritative: a trim can land before the first read),
`write(WriteTerminalRequest)`, `resize(ResizeTerminalRequest)`,
`close(CloseTerminalRequest)`, `open_cli(OpenCliTerminalRequest)`,
`open_shell(OpenShellTerminalRequest)`, `open_agent(OpenAgentTerminalRequest)`,
`resize_agent(ResizeAgentTerminalRequest)`,
`capture_session(CaptureSessionRequest)`,
`mint_codex_session(MintCodexSessionRequest)`,
`session_exists(SessionExistsRequest)`.

`TerminalAttachment { terminal_id: String, live: RingReader }`. The holder reads
the ring itself (`RingReader::recv` yields `TerminalChunk`: raw bytes at their
absolute offset, then the exit), so a reader that waits leaves output in the ring.

`launch_agent(LaunchAgentRequest)` returns `(TerminalAttachment, PtyLaunched)`. It
resolves the engine from `settings.multiplexer.engines` (else the builtin), builds the
argv itself, and gives the PTY the agent's `HYPRLAYER_*` env unless agent control is
`off`. `claude-code`, and `codex` 0.164 or newer, also get hooks that report through
`hyprlayer-server hook`, and reach the `hyprlayer` MCP server: claude's `--mcp-config`
and `--settings` files live under `<app data>/agent-control/launch/<terminal id>/` until
the PTY exits. An engine whose
args carry their own `--settings` launches unhooked, and so does any other engine. An
unhooked codex with no session id is minted with `codex exec` first, and
`PtyLaunched.provider_session_id` carries the id. `list_pty_agents(Option<&str>)`
returns the hooked agents, plus unhooked ones an agent spawned (`PtyAgent.spawned_by`,
`hooked: false`), optionally for one workstream; each state change sends
`RuntimeEvent::PtyAgentChanged`, which the server forwards only to connections that
announced it. The `pty_hook_signals` E2E scenario is their headless test.
`LaunchAgentRequest.lineage` is `None` for the desktop's launches; an agent's spawn sets
`PtyLineage { parent, depth, mode }`, which becomes the PTY's identity and an in-memory
link to its parent until it exits.

### `AgentControlService`

What an agent spawned by the runtime may ask of it. `identity_env(AgentIdentity)` mints a
per-spawn token and returns the `HYPRLAYER_*` env plus the `TokenGuard` that revokes it, or
`None` with no endpoint or at `off`; `session_lineage(&Session)` gives a session's parent
and depth (one per agent hop). `identify(&str) -> AgentIdentity` looks a token up (`agent_control_denied` once its
spawn has exited); `level_of(&AgentIdentity)` resolves the level per call from the
session's live permission mode, so a bypass caller is `full` unless the setting is `off`;
`whoami(&AgentIdentity) -> AgentWhoami`. `notify` and `request_attention` send
`RuntimeEvent::UiRequested { Notify }` for the caller's workstream, which the server
forwards only to connections that announced it. `check_workstream`, `check_session`,
`check_goal`, `check_doc` (a write, attaching included, takes only a doc mapped to the
caller's project; a doc attached to its workstream only reads), `check_project`,
`check_terminal` (a PTY agent the server launched, never a plain shell or script) and
`check_own_goal` (the caller's or a descendant's goal) refuse out-of-scope ids as
`agent_control_denied`, and
`project_scope` returns what a list verb keeps. `report_signal(&str, &AgentSignal)` folds
a hook's signal into its PTY agent, and titles it from its first prompt;
`report_status(&str, AgentStatusReport)` applies a claude statusLine run.
`model_switch_pending(&str) -> bool` tells a claude's `PreModelSwitch` hook whether the
status bar is switching it right now.

### `PtyControlService`

The status bar's changes to a hooked claude PTY, made session-only by driving its TUI
against a terminal-emulated copy of its screen. `set_model(&str, &str) -> PtyControlOutcome`
picks the model's row in `/model` by the way round that never lands on "More models" and
presses `s`, confirmed by the picker's `PostModelSwitch`, the statusLine or claude's own note;
`Relaunch` asks the desktop to restart an idle agent with `--resume`, `--model` and the
session's `--permission-mode` and `--effort` when claude never confirmed it. Any failure with a
picker on screen sends it one Esc. `set_effort(&str, &str)` slides `/effort`, and
`set_permission_mode(&str, &str)` takes claude's own mode key (`auto` included) and reaches
it with `/plan` or shift+tab, confirmed by the footer. Each holds the terminal's input lock,
which an agent's message also takes, and refuses an agent that is asking its user something
or not showing its input box (`pty_control_failed`). It never sends a digit, an Enter in a
picker or a typed `/model <x>`: each saves a claude default, the model one on the account.

Mutating verbs need `require_full(&AgentIdentity)`: level `full`, not report-only, and not a
codex session or PTY outside bypass (codex approves the `hyprlayer` tools unasked).
`check_goal_checks(&AgentIdentity, &[GoalCheck])` refuses a command check, a shell on the
server, from a caller outside bypass; the server runs it for `start_goal` and `update_goal`.
`check_descendant(&AgentIdentity, &str, or_self: bool)` refuses a session or terminal the
caller did not spawn. Lineage no row can hold (anything a terminal spawned, and terminals a
session spawned) lives in memory until the child's PTY exits or its session row is deleted;
a session whose terminal parent is gone counts as `max_depth` deep. `check_spawn(&AgentIdentity,
&str, Stage, Option<Harness>, Option<PermissionMode>) -> SpawnCheck` (it also takes the
attached docs, each of which must pass the read scope check, or the write one for an
Implement or Validate start, which activates the plans it attaches) runs every spawn
refusal before anything is written: level, project, `max_depth`
and `max_live_children` (`agent_limit_reached`), a permission mode above the caller's
own (Plan < Default < AcceptEdits < Bypass; unset means the caller's), and, outside bypass, a
stage whose pre-approved tools the caller's own stage lacks
(`pipeline::pre_approves_within`; a terminal counts as General). An enabled Lead skips that
stage comparison, so its children get their stage's own lists; the mode ceiling still holds. The `SpawnCheck` holds the
caller's spawn lock until it is dropped, after the child is live.
`spawn_session(&AgentIdentity, SpawnSessionRequest) -> Session` starts a composer session
with origin `agent` and no stream: its first turn is sent before it returns, headed
`[from agent "<caller>" · <caller id>]` and attributed to `agent:<caller id>`, and a failed
launch leaves no row. It sends `UiRequested { OpenSessionTab { focus: false } }`.
`wait_session(&AgentIdentity, &str, WaitUntil, u32) -> WaitOutcome` returns once the
session is idle, needs a person, or exits (each `until` also stops at the later ones), when
an idle session has not moved for 5 s (`stalled`), or at the timeout (capped at 600 s).
`send_message(&AgentIdentity, &str, &str)` sends a headed, attributed turn and counts a
hop once it is delivered, except a Lead's turn into its own descendant and an agent's report
to the session that spawned it; past `max_agent_hops` without a human turn it refuses with
`agent_limit_reached` and notifies the user once. A target running in a higher permission
mode than the caller is refused unless the caller spawned it. `note_human_turn(&str)` resets a target's hops; the server calls
it for a desktop's `send_user_message`, and `TerminalService::write` for typed input.
The `agent_spawn_and_message` E2E scenario is the headless test of these.
`spawn_agent(&AgentIdentity, SpawnSessionRequest) -> SpawnedAgent` is what the MCP
`spawn_agent`, `approve_plan` and `validate_plan` tools call. When
`MultiplexerSettings::action_engine` names an engine (multiplexer on, `actions_in_cli` on), it
starts a PTY agent there instead of a session (using the requested `harness`'s engine when set
and enabled), unless that engine is disabled, the caller asked for a model or effort that only
another harness takes, or the engine is unhooked and the caller isn't in bypass. The PTY agent's first turn is the stage prompt the desktop's app actions get
(`pty_first_prompt`), with the header after it and the caller's mode passed explicitly so the
stage's default mode can't outrank it. `agent_spawn_in_cli` is its E2E scenario.

The Lead Engineer: `message_lead(&str, &str, Option<ClientRef>) -> String` refuses with
`lead_disabled` when `AgentControlSettings::lead.enabled` is off and `lead_needs_git` for a
folder project. It adopts the project's active in-place workstream ("main"), or creates one
titled "Lead Engineer" on the checkout's current branch (`lead_needs_branch` for a detached
or unborn HEAD), then sends the text to the newest unarchived Lead session there, resuming it
first, or starts one: General, claude, the Lead's model and effort, row `origin = 'lead'`
(read back as `origin: User, lead: true`). A Lead launch runs as the inline
`hyprlayer-lead-engineer` agent (`lead::agent`), whose prompt carries the enabled guardrail
rules and, under `LeadRuleScope::InheritAndFile`, the body of the project's
`.claude/agents/lead-engineer.md`, read again at every launch and resume. A Lead's identity is
`full` unless the level is `off`, and its spawns count against `lead.max_live_children`.
`send_to_lead(&str, LeadSend, Option<ClientRef>) -> String` is the same for the first message sent from
the Lead's chat after a clear.
A Lead that sits gets it. With none, the new Lead starts with the model, effort and permission mode in
`LeadSend::launch`, and picks for another engine are refused with `lead_other_engine`. That permission mode is also
the most a sitting Lead may run in: if it now runs higher, the message is refused with `lead_mode_higher` and nobody
gets it. A repeated `client_message_id` is delivered once.
`clear_lead(&str)` takes a Lead's seat and returns once its harness has exited, so the next message starts a new
conversation.
`list_leads() -> Vec<LeadView>` gives each git project's main, Lead session, live children and
the workstreams it drives (an unarchived `agent` session whose parent is one of the project's
Lead sessions). Both RPCs are closed to agents. `ProjectService::remove` archives main first
when it holds a Lead session and no other workstream is active.

Leads of different projects write to each other in threads
(`runtime/agent_control/lead_threads.rs`, `store/lead_threads.rs`). A sitting Lead calls
`list_peer_leads`, `read_lead_thread`, `send_lead_message` (a `title` makes it a handover) and
`update_lead_handover`. `gate` decides in the storing transaction whether a message goes or
waits for the user. A marked risk, a replacement for a sent-back handover and anything after
`LEAD_UNATTENDED_MAX` messages with no word from the user and no work moving always wait.
Otherwise it goes when both Leads run in bypass mode, or, for a message, when the user allowed
the rest of its thread. A running Lead counts as bypass (`lead_mode`) when the Lead setting is bypass,
or when the user picked bypass in its chat since the server started and hasn't changed the setting's
mode since. `lead_reviews`, `decide_lead_review` and `allow_lead_thread` are the user's and closed to agents. A Lead's own tools show it the other
side's messages only once it has read them (`heard_by`). `lead_post.rs` hands a project's Lead one
cleared message at a time, starting it if needed. `SessionService::send` with `letter` set makes the
last check (`clear_letter`) and the hand-off one step under the read side of the runtime's
`lead_clearance`; whatever changes what may go (a Lead's mode, the settings, the thread's switch, a
replacement, a removed project, which Lead sits) takes the write side. A message is delivered once
the Lead that sits has read it. One read by a Lead that was replaced meanwhile (`read_by`) also goes
to the Lead that took over. A message a harness gives back unread is checked again, and the ones
behind it don't wait for it. An accepted handover joins the project's queue with `handover_id` and
`asked_by`.
Removing a project keeps its threads for the other one under the removed project's name and closes
what was open in them; adding the same folder again finds them, and they go once both are gone.
Every change sends `RuntimeEvent::LeadThreadsChanged`. The protocol is model-checked by
`verify-lead-threads`.

PTY agents: `spawn_pty_agent(&AgentIdentity, SpawnPtyAgentRequest) -> PtyAgent` refuses an
engine id that is neither configured nor builtin, or a stage other than General on an engine
other than claude-code, runs the spawn checks for its stage (bypass only from a bypass caller), launches through `launch_agent` at 120×32,
sends `UiRequested { OpenTerminalTab }`, and pastes an optional first prompt, opening on the stage's command, once the TUI is
ready (its first idle when hooked, 3 s of quiet otherwise). A claude-code child in a worktree the
app made gets "Yes" on claude's folder-trust prompt, read from its screen; any other startup prompt
waits on the user. `send_pty_message(&AgentIdentity,
&str, &str)` pastes a headed message into a descendant PTY agent as a bracketed paste, then
Enter 100 ms later; it counts a hop, never a human turn, and refuses while the target is
asking its user something. `read_terminal(&AgentIdentity, &str, u32) -> String` returns the
last lines (at most 500) of a PTY agent's scrollback with escape sequences stripped.
`wait_pty_agent(&AgentIdentity, &str, WaitUntil, u32) -> WaitOutcome` is `wait_session`
over a hooked agent's folded state; an unhooked one is refused. `interrupt_pty_agent` writes
Esc into a descendant PTY agent and `kill_pty_agent` closes its terminal. When a
PTY agent starts asking (permission or question), the registry sends
`UiRequested { Notify { terminal_id } }`; a desktop with its terminal open notifies by itself and skips it. `start_goal(&AgentIdentity,
StartGoalRequest) -> Goal` runs a goal on the caller or a descendant, or on a new session
under the spawn checks with origin `agent`. `reveal(&AgentIdentity, RevealTarget)` sends
`UiRequested { Reveal }` for the caller's workstream. The `agent_breadth` E2E scenario is
the headless test of these.

The server decides which commands an agent connection may call (`agent_access.rs`); this
service only resolves identity, level and scope. The `agent_control_read` E2E scenario is
its headless test.

### `ScriptService`

`settings(ScriptSettingsRequest)`, `run(RunScriptRequest)`,
`stop(StopScriptRequest)`, `output(ScriptOutputRequest)`,
`runtime(ScriptRuntimeRequest)`, `running_ids()`,
`run_lifecycle(RunLifecycleRequest)`.

`ScriptOutput` and `LifecycleResult` are aliases for `Option<String>` and
`Option<RunPhase>`; `None` from `run_lifecycle` means no script was configured
for that kind, which is a skip and not a failure.

## Errors

`CoreError` and the `Result<T, E = CoreError>` alias are both re-exported at the
crate root. `CoreError::code()` gives a stable string code and
`CoreError::remedy()` an optional call-to-action; the desktop shell converts
both into its IPC error envelope. A `remedy` of `None` means there is no useful action to offer,
not that one was forgotten.

The lifecycle-specific codes: `runtime_in_use`, `runtime_already_started`,
`runtime_stopped`.

## Models

`hyprlayer_core::models` is `hyprlayer-models` re-exported whole. `serde` is
its only dependency. The principal durable values are also
re-exported at the core crate root for convenience: `Harness`, `PermissionMode`,
`Stage`, `ProjectRecord`, `ProjectSource`, `RuntimeEvent`, `ScriptKind`,
`Session`, `SessionEvent`, `SessionLogEntry`, `SessionState`, `Workstream`,
`WorkstreamDoc`, `WorkstreamStatus`, `WorktreeMode`.

`AppSettings` is deliberately **not** a model: the file mixes secrets, provider
configuration, and desktop preferences, so the value and its store stay together
in `hyprlayer_core::settings` (ADR-0008, Type ownership).

## Not supported API

`hyprlayer-core` still declares 31 `pub mod`s. Only the ones named above are
supported. Everything else is implementation detail with **no stability
promise** — provider protocols (`claude`, `codex`, `opencode`), raw stores
(`store`), concrete registries and watchers (`index`, `runtime::script_registry`,
`runtime::terminal_registry`), Git and process implementations (`gitops`,
`process`, `worktree`), the CLI wrapper (`hyprcli`), log scrubbing (`redact`), and
driver internals.

They are public only because `hyprlayer-app` still reaches through them for the
desktop carve-outs ADR-0008 enumerates. That is a migration aid, not a contract:
renamed fields and inherent methods under those modules change without notice,
and no pre-refactor path carries a compatibility guarantee.

Adding a method to the supported surface requires an update to this document and
a headless integration test.
