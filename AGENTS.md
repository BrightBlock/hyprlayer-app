# hyprlayer-app

## Build & verify

| Command | What it does |
|---|---|
| `cargo fmt --all` | Format the Rust workspace — **run before every push** |
| `cargo clippy --workspace --all-targets` | Must be warning-free |
| `cargo xtask lint` | The Rust/GPUI side's lint: no unit tests, no private names, signing values or key files in tracked files, then the server compat check |
| `cargo nextest run -p hyprlayer-e2e` | The E2E scenarios, one process each, in parallel; the only Rust tests the repo keeps |
| `cargo run -p hyprlayer-app --example export_bindings` | Regenerates `src/lib/bindings.ts` |
| `pnpm typecheck` / `pnpm lint` | the Tauri frontend's tsc; ESLint (enforces import boundaries), then `cargo xtask lint` |
| `pnpm build` | typecheck + vite build |

Run the compile gate (fmt, clippy, typecheck, lint) before pushing. There is no CI (releases are built locally), so
unformatted code or a drifted `bindings.ts` stays in the tree until someone trips on
it. The release gate, `scripts/release.sh`, runs the E2E scenarios as one `cargo nextest
run -p hyprlayer-e2e --run-ignored all`, which adds the container tier and the desktop's ssh sign-in. On macOS that Rust half,
`scripts/gate-tests.sh`, runs on the Linux test host; `GATE_HOST=local` runs it here, which
needs Docker and cargo-nextest 0.9.145+ (`brew install cargo-nextest`). It leaves out the GPUI scenarios, which
the GPUI release's gate (`cargo xtask gate`, the same run plus the GPUI crates and scenarios) adds. `release.sh`,
which still publishes Tauri, then runs
`scripts/gate-tests-tauri.sh`'s Tauri bindings export alone, brings `bindings.ts` back and fails on drift; the GPUI
release (`cargo xtask release`) doesn't.
One gate runs per host at a time: `scripts/gate-lock.pl` and `cargo xtask gate` take the same lock and refuse a
second while one holds it.

**The desktop release is `cargo xtask`** (`xtask/`, out of the gate and never published): `cargo xtask preflight
rc` checks everything a release needs in seconds, `cargo xtask release <rc|promote|patch|x.y.z>` cuts, gates,
builds, signs, notarizes and publishes, `release resume` carries on one that stopped, and `--dry-run` prints
each command instead of running it. It runs from a plain ssh session: signing uses the release keychain that
`cargo xtask setup-mac-signing` makes once, never the login keychain. Every signing or personal value (identity,
notary key, website repo, authors) comes from the environment or `~/.config/hyprlayer-release/release.env`;
none is written in the repo, and `cargo xtask lint` rejects identities, team ids, key files and personal
emails in tracked files. No Node runs in the GPUI build, release or gate path; Node and pnpm are only the
Tauri app's frontend build. See `docs/RELEASING-desktop.md`.

**Lean testing** (the Mac and the test hosts are shared). Implementers run `scripts/e2e.sh affected`: it runs only
the E2E and gpui scenarios the branch's own changes reach, per `crates/hyprlayer-e2e/affected.toml`, and any
change outside that map runs the full tier. Where a change needs a validator, it runs the same per PR or stack: `affected`, the compile gate and
any triggered TLA+. `scripts/e2e.sh full` runs once on main after a batch of stacks merges, not per stack (the release
gate still runs its own): on macOS it runs everything but the gpui half on
the Linux test host (Linux's gpui leg included), with that half here at the same time, fetches the reports into
`target/e2e/remote/` and compares them with the goldens (`E2E_HOST=local` runs it all here). `scripts/e2e.sh list` prints the choice without running it. Both reuse a server built once per main
commit in `${XDG_CACHE_HOME:-~/.cache}/hyprlayer-e2e/server/` unless the branch changes the server's crates.
After merging main into a branch, rerun only the compile gate and the scenarios the conflicts touched. Live checks
(verify-hyprlayer) drive only what the builder didn't capture; validators reuse the builder's parity captures.
Only one heavy job (full E2E, the container tier, TLC) runs at a time per host, across all agents.
A new scenario, or one that starts covering a new area, adds its lines to `affected.toml`.

**The test hosts.** Remote work goes to the Linux and Windows test hosts named in the untracked
`~/.config/hyprlayer-dev/hosts.env` (copy `scripts/hosts.env.example`; `scripts/hosts.sh` loads it, and the environment wins).
`cargo xtask lint` rejects private host, user and path names in tracked files.

**Docker: the Linux test host for tests, the Mac's Docker Desktop for release builds.** The gate's Rust half, the
container tier (`scripts/e2e.sh containers`), the verify skill's `container.sh` and `win-clippy` use the test host's
Docker. `eval "$(scripts/remote-host.sh env)"` points `docker` at it (x86_64) for the shell; `container.sh` and
`verify.sh` do it themselves. `release-local.sh`'s Windows and Linux legs (`scripts/builders/run.sh`), its Linux
`--smoke`, and `stage-server-binary.sh`'s Linux build use the Mac's local Docker Desktop (arm64, cross-compiling).
The GPUI desktop's release builds with `cargo xtask build <linux|windows>` instead, on the same images, and its
Windows leg is the exception: it compiles natively on the Windows test host over ssh (so gpui's shaders come from
fxc.exe) and only signs and packs in the container. With that host down the leg fails; nothing falls back to cargo-xwin.
A `-v` bind mount names a path on that host, so `scripts/remote-host.sh sync` copies the tree there first: git's
tracked and unignored files plus `dist/`, pruning the rest except the host's own `target/`, `src-tauri/binaries/` and
`node_modules/`.
`scripts/remote-host.sh win-clippy [args]` runs Windows clippy (cargo-xwin) there.
`scripts/smoke.sh claude|codex|opencode [test filter]` runs hyprlayer-e2e's real-CLI driver smokes there (`SMOKE_HOST=local` runs them
here). The test host's codex login is a free plan, so `HYPRLAYER_CODEX_MODEL` defaults to one it allows.

TLA+ runs only when its skill's trigger files are touched, and each `verify-*/check.sh` runs TLC on the Linux test host
(`.claude/skills/tlc.sh`; `TLC_HOST=local` runs it on the Mac). nextest defaults to 8 threads (`-j` overrides).

Every Rust build compiles `crates/ghostty-vt`, whose build script needs Zig 0.16.0:
`mise install` reads the pin in `mise.toml`, or set `ZIG` to the binary. The scripts that build Rust put the pinned
Zig first on PATH themselves (`scripts/zig.sh`), whatever the shell's default, and seed Zig's package cache from
`vendor/zig-pkg`, so the build fetches nothing. After updating `vendor/libghostty-vt`, run `scripts/vendor-zig-pkg.sh`.

When a clippy lint is wrong for the code (a `#[tauri::command]` whose arity *is* the
IPC contract), add `#[allow(clippy::...)]` with a comment saying why rather than
reshaping a signature the bindings depend on.

## Architecture

```
hyprlayer-models → hyprlayer-core → hyprlayer-server → src-tauri (hyprlayer-app)
 serde contracts    all logic,        one runtime,       thin client: IPC,
                    HyprlayerRuntime  socket/SSH relay   desktop integrations
                    facade, no Tauri
```

`hyprlayer-proto` holds the wire protocol; `hyprlayer-e2e` drives the real server.
`hyprlayer-client` holds the desktop's UI-free client logic (supervisor, provisioning, hosts, ssh
sign-in, paths); `src-tauri` re-exports it and keeps only the Tauri wiring.
`docs/architecture/rust-runtime-library.md` is the runtime API reference.

The frontend mirrors this: routes are wiring, features are content, `src/lib` and
`src/components` are the shared foundation. Imports only point downward
(see `.claude/rules/frontend-layering.md` before editing `src/`, and
`.claude/rules/ia-vocabulary.md` for the naming glossary; Claude Code loads these
automatically, other agents should read them).

## Where things live

| If it... | Put it in... |
|---|---|
| Is a shared vocabulary type (Stage, Harness, DocKind, PermissionMode) | `src/lib/domain/`, derived from Rust bindings, never re-declared |
| Is a shared UI primitive or visual convention (popover, dialog, row height, hover) | `src/components/ui.tsx` — check there and ADR-0006 before inventing one |
| Is an icon | `<Icon name size>` from `src/components/Icon.tsx`: add a semantic key to its registry, never import `lucide-react` or draw an `<svg>` |
| Is a shared formatting / path helper | `src/lib/format.ts` / `src/lib/path.ts` |
| Is a terminal/PTY concern | `src/lib/terminal/` |
| Is an agent-bundle (`~/.claude`) backup/restore/diff concern | `crates/hyprlayer-core/src/agent_bundle.rs`; its GitHub probe goes through `ProviderHttp` in `runtime/agents.rs` |
| Is a skill install, source, lock or link concern | `crates/hyprlayer-core/src/skill_sources/` via `SkillService` |
| Is a Hyprlayer Cloud account or sign-in concern | `crates/hyprlayer-core/src/account/` + `runtime/account.rs`, per `docs/adr/0011-cloud-account.md`; the loopback runs from `src-tauri/src/commands/account.rs` |
| Is used by one feature / by two or more | that feature's directory / graduate to `src/lib/` or `src/components/` |
| Is a route | `src/routes/` — layout, params, pane wiring only; no domain types or store imports |

## Making a change

**A new IPC command.** Logic in a `hyprlayer-core` runtime service. Add a line to the
command table in `crates/hyprlayer-server/src/rpc.rs` and implement it in
`crates/hyprlayer-server/src/dispatch.rs`. Then add a thin `#[tauri::command]` in
`src-tauri/src/commands/` that calls `state.client()?.<command>(…)` and returns
`CmdResult<T>`, and list it in `collect_commands![]` in `src-tauri/src/lib.rs` — miss
that and it never reaches the bindings. Run `cargo run -p hyprlayer-app --example export_bindings` to
regenerate `bindings.ts`, and commit it. On the frontend,
`unwrap(commands.yourCommand(...))` from `src/lib/ipc.ts` throws the typed error.

**Server versioning.** Changes under `crates/hyprlayer-{server,core,models,proto}`
need a server version bump before release (`release.sh` and `cargo xtask preflight` enforce it). Raise
`MIN_SERVER_VERSION` only when the app depends on the change;
`cargo xtask check-server-compat` (in `cargo xtask lint`, the gate and `release.sh`) fails when an
RPC the app calls is missing or different at `server-v<MIN_SERVER_VERSION>`. Its
fixtures run with `scripts/test-server-compat.sh`.

**Errors.** `CoreError` converts into the error envelope on its own; app-level
failures use the constructors in `crates/hyprlayer-client/src/error.rs`. The UI reads them with
`errorMessage` / `errorRemedy`; a `remedy` of `None` renders no call-to-action.

**Migrations.** `MIGRATIONS` in `crates/hyprlayer-core/src/store/migrations.rs` is
append-only, applied by `PRAGMA user_version`. Add a step; never edit a shipped one.

**Frontend state.** Shared server state goes through the react-query hooks in
`src/lib/queries.ts`. One-shot imperative calls (PTY attach, resize) call
`commands.*` directly. Client state is zustand, in the feature that owns it.

**Tests.** Automated proof is the needed E2E scenarios, the live verify skills that drive the app
(`verify-hyprlayer`) and the TLA+ models (`.claude/skills/verify-*`); there are no unit or crate tests, and
`pnpm lint` fails on any `#[test]`, `cfg(test)`, `tests/` dir outside `crates/hyprlayer-e2e`, or `*.test.ts(x)`.
A fix's proof is a scenario that fails without it, a TLA+ rule, or a live verify-hyprlayer check. A scenario
is needed when it is a user-facing surface's one smoke or guards a bug that shipped; add one only on those
terms. `crates/hyprlayer-e2e` runs the real `hyprlayer-server`
in a sandboxed profile (needs `git` and a released hyprlayer CLI: each sandbox is seeded
from that release's agent bundle in `target/e2e/cli-assets/`, fetched once per CLI version;
nothing in the E2E or GPUI build and test path runs `node`). Each
scenario writes `target/e2e/<scenario>/` and compares its `report.json` with
`crates/hyprlayer-e2e/golden/`: `HYPRLAYER_E2E_BLESS=1` rewrites a golden (review the
diff like code), `HYPRLAYER_E2E_KEEP=1` keeps the sandbox, and `HYPRLAYER_E2E_SERVER_BIN`
runs a prebuilt server instead of building one per test process (once per run under
nextest; the gate points it at the sidecar build). The `--ignored` container
tier runs a Linux host in Docker over the same `ssh … relay` the desktop uses; the
desktop's own ssh sign-in (askpass prompts, shared connections) is `ssh_sign_in`, driven by the e2e crate's
`e2e-askpass` helper bin.
Under nextest a container test outside the `docker` test group in `.config/nextest.toml`
panics: that group caps how many share the Docker VM.

**Running it.** `pnpm tauri dev`. This can trigger the installed release app's
auto-updater, so a fresh mtime on the release binary is not evidence your change
shipped; check the bundle's contents.

### Merging

A stack whose triggered TLA+ check passed at its tip, with the implementer's checks green, needs no
validator: the passing run is the validation. A small PR with no TLA+ trigger (a UI fix, a one-liner, a test
or docs cleanup) may merge once the Lead has read the diff and checked its logic. A larger change no TLA+
check covers, or any PR the owner asks to have validated, needs a validator's `verdict: promote` for its
head. Once validated, no further approval is needed. `main` needs a PR and the `CLAAssistant` check
but no approving review, so squash with plain `gh pr merge`, pinned to the validated head:

```sh
n=<PR number> sha=<validated head SHA> below=<validated head of the PR below, or origin/main>
gh pr merge $n --squash --match-head-commit $sha \
  --subject "$(gh pr view $n --json title --jq .title) (#$n)" \
  --body "$(git log --no-merges --format=%B $below..$sha)"
```

Pass `--body` every time. GitHub's default squash body lists every commit on the branch, so
a PR higher in a stack would repeat the commit messages of the PRs below it. Keep
attribution trailers and WIP or resume notes out of every commit, read the body before
merging, and check `git log -1 --format=%B origin/main` after each merge.

A stack merges bottom-up, one PR at a time. The repository deletes a merged head branch,
and GitHub then retargets the PR above to `main`. Before the next merge, wait until that PR's
`baseRefName` is `main` and it is `MERGEABLE`, then fetch `main` and its `headRefOid`. The
tree you merge must be the validated tree plus only what `main` gained from outside the stack:

```sh
below=<validated head SHA of the PR below> validated=<this PR's validated head SHA>
git merge-base --is-ancestor $below $validated
git rev-parse <headRefOid>^{tree}
git merge-tree --write-tree --merge-base=$below origin/main $validated
```

If `$below` is an ancestor and `merge-tree` writes a tree cleanly, merge. If the head did
not move, GitHub builds that same tree. If it moved, its tree must match: use it as `sha`
and show the comparison in a PR comment. If the PR is `CONFLICTING` because its branch carries the
lower PR's commits, have its owner merge `origin/main` into it, keep the PR's side of
each conflict, check that the new head's tree equals the `merge-tree` result, and push.
If `$below` is not an ancestor, `merge-tree` reports a conflict or the trees differ, stop
and have it validated again: a lower PR fixed after this one was validated would
otherwise be undone. A match says nothing about how outside code changes work with the
stack, so if `main` gained more than docs from outside it, run the compile gate on that tree
before merging. `--merge-base` is needed because the PR below landed as a squash: without
it git falls back to the commit under the whole stack, finds the lower PR's changes on
both sides, and can report a conflict that is not there. The bottom PR has no PR below,
so leave `--merge-base` out for it.

For example, #263 (validated `61dae8e2`) was squashed onto `main` as `773b5a33`, and #264's
branch, which carried #263's commits through merge commits, became `CONFLICTING`.
Merging `origin/main` into it gave `1ddc9cad`, whose tree equals the expected one:

```sh
git merge-tree --write-tree --merge-base=61dae8e2 773b5a33 3a59c3f2   # a1e134e5
git rev-parse 1ddc9cad^{tree}                                          # a1e134e5
```

Never force-push: if a branch commit's message is wrong, override it with `--body` or open
a new PR from a fresh branch.

## Comments

Prefer names, types, and small functions over comments. Comment only a surprising
platform/protocol constraint, safety invariant, or tool directive, briefly, above the
code. Never narrate control flow, restate a signature, add section banners, or keep
implementation history.

## Rust style

Functional first:

- **Expressions over statements:** `match` / `if let` / `if` as values, not if/else
  chains assigning a `let mut`.
- **Option/Result combinators** (`map`, `and_then`, `ok_or`, `unwrap_or_else`,
  `filter`, `zip`, `?`) over nested if/else and `is_some()` then `unwrap`.
- **Iterator chains** (`filter_map`, `fold`, `any`, `find`, `collect`, and
  `collect::<Result<_>>` for fallible loops) over index loops and push-into-`mut Vec`.
- **Immutable by default;** `let mut` only where a value really mutates.
- **Small pure functions** over long imperative blocks.
- A plain loop or early return is fine when the functional form reads worse (an
  async loop with `.await`s, a complex `break`).

```rust
// before
let mut names = Vec::new();
for (branch, _) in branches.flatten() {
    if let Ok(Some(name)) = branch.name() {
        if !name.ends_with("/HEAD") { names.push(name.to_string()); }
    }
}
// after
let names: Vec<String> = branches
    .flatten()
    .filter_map(|(branch, _)| branch.name().ok().flatten().map(str::to_string))
    .filter(|name| !name.ends_with("/HEAD"))
    .collect();
```

## ADRs

The decisions in `docs/adr/` are binding. They are long, so they are not loaded
automatically: **read the relevant ADR before changing its area.**

| ADR | Read before touching | The rule in one line |
|---|---|---|
| 0001 | workspace layout, `bindings.ts`, CLI config types | Bindings are generated (now by the `export_bindings` example) and committed; CLI config types are re-declared in `core/src/config/types.rs`, not imported |
| 0002 | anything that reads or writes the CLI's `config.json` | The CLI is its only writer; the app reads, watches, and mutates through CLI commands (two named exceptions) |
| 0003 | frontend imports, registration seams | Imports point downward only; the foundation reaches features through seams wired in `main.tsx` |
| 0004 | closed-vocabulary enums, naming | Vocabulary enums live in Rust with serde + specta; commands are `domain_verb`, PTY commands `pty_*` |
| 0005 | git operations | git2 for local reads; the system `git` binary (`git_in`) for anything touching a remote |
| 0006 | UI styling: dialogs, rows, hover, menus, type scale, icons | `Dialog` takes `size`, never a `max-w-*` class; rows use `rowClass`; floating panels use `Popover`; Tailwind's `text-xs`…`text-3xl` don't exist — use the named type tokens; animate and transition only `transform` and `opacity` |
| 0007 | stage guardrails, harness launch policy, codex | `capability::launch_policy` is the single stage → harness mapping; codex floor is 0.155.1 |
| 0008 | crate boundaries, runtime facade, core hermeticity | No Tauri in core; no HTTP client or `Db` handle in the shell; core reads no ambient env/home paths |
| 0009 | `hyprlayer-server`, RPC, remote hosts, server versioning | The runtime runs in the server; the desktop is always a client |
| 0010 | skill installs, skill stores, skills.lock | Installed skills live in app-owned stores reached by per-skill links; the CLI must not claim them |
| 0011 | Cloud sign-in, `account.json`, the Cognito pools | The server holds the session and the PKCE verifier; the desktop only runs the loopback and the browser; the pool follows the build profile |
| 0012 | hand-run tests that open, merge or close real PRs | Run them in the private live-test repo (`HL_LIVE_TESTS_REPO` in hosts.env) via the dev instance, never against a real project |
| 0013 | `hyprlayer-ui`, `hyprlayer-desktop`, the GPUI pins, the drive bridge (proposed) | `gpui-component`, `gpui-pre` and `gpui-pre-platform` move together on `=` pins; GPUI stays out of the server gate; `hyprlayer-native` ignores `HYPRLAYER_APP_*_DIR` |
