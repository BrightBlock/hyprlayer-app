# hyprlayer-app

## Build & verify

| Command | What it does |
|---|---|
| `cargo fmt --all` | Format the Rust workspace — **run before every push** |
| `cargo clippy --workspace --all-targets --features hyprlayer-e2e/gpui -- -D warnings` | Must be warning-free. CI runs it, so don't run it before a push |
| `cargo xtask lint` | No unit tests, no private names/signing values/key files in tracked files, no unmarked comments added since origin/main, `affected.toml` validation, that each klaw model whose code changed was changed or reviewed, a specific `// windows:` blocker on every E2E platform gate, and the server compat check |
| `cargo nextest run -p hyprlayer-e2e` | The E2E scenarios, one process each, in parallel; the only Rust tests the repo keeps |
| `cargo build -p hyprlayer-desktop -p hyprlayer-server` | Build the GPUI desktop (`hyprlayer-native`) and server binaries |

CI runs the compile gate on every PR: `Lint` runs `fmt`, `cargo xtask lint` and the attribution and secret checks, and `Clippy` runs
on Linux and Windows. The merge queue's check covers macOS, and CI runs it once a day on `main`. Before pushing, run only `cargo fmt --all` and `cargo xtask lint`, which take seconds; the
repo is public and CI can't see the names in `hosts.env`, so only the local lint catches those. Leave clippy to CI and
fix what it reports. Clippy runs once per stack, on its top PR, and reports on the PRs below: push a stack's branches
together, and keep each one merged into those above it. CI runs no E2E scenarios, and releases are built locally.

The release gate, `cargo xtask gate`, runs `fmt`, `clippy`, the E2E scenarios as one `cargo nextest
run -p hyprlayer-e2e --run-ignored all` (adding the container tier and the desktop's ssh sign-in), a `packaged`
desktop check, and the GPUI E2E scenarios. On macOS it runs on three hosts at once: that gate on the Linux test host,
the E2E scenarios that build on Windows plus the GPUI tier on the Windows test host, and the non-container scenarios
plus the GPUI tier here. It records a pass only when all three passed and the tree did not change meanwhile;
`--skip-platform <p>` leaves a leg out (never all three) and `GATE_HOST=local` runs only the gate here, and either then
needs `--allow-skipped` to record a pass, which names the platforms that ran and counts only for a gate that asks for
no more than those. A release needs a pass on all three. `GATE_HOST=local` needs Docker and cargo-nextest 0.9.145+ (`brew install cargo-nextest`).
One heavy job runs per host at a time: `cargo xtask gate` and `cargo xtask e2e full` hold the host's gate lock (each
leg on its own host) and refuse to start while another holds it; `cargo xtask gate --probe` (and
`scripts/remote-host.sh gate-probe`) asks whether it is free.

**The desktop release is `cargo xtask`** (`xtask/`, out of the gate and never published): `cargo xtask preflight
rc` checks everything a release needs in seconds, `cargo xtask release <rc|promote|patch|x.y.z>` cuts, gates,
builds, signs, notarizes and publishes, `release resume` carries on one that stopped, and `--dry-run` prints
each command instead of running it. It runs from a plain ssh session: signing uses the release keychain that
`cargo xtask setup-mac-signing` makes once, never the login keychain. Every signing or personal value (identity,
notary key, website repo, authors) comes from the environment or `~/.config/hyprlayer-release/release.env`;
none is written in the repo, and `cargo xtask lint` rejects identities, team ids, key files and personal
emails in tracked files. No Node runs in the build, release or gate path. Every host-side release and
deployment step is an xtask command (`cargo xtask help`); the only scripts left run inside the builder
containers or on the Windows hosts, listed in `docs/RELEASING-desktop.md`.

**Lean testing** (the Mac and the test hosts are shared). Implementers run `cargo xtask e2e affected`: it runs only
the E2E and gpui scenarios the branch's own changes reach, per `crates/hyprlayer-e2e/affected.toml`, and any
change outside that map runs the full tier. Where a change needs a validator, it runs the same per PR or stack: `affected` and
any triggered klaw model. It reads the compile gate's result from the PR's checks. `cargo xtask e2e full` runs once on main after a batch of stacks merges, not per stack (the release
gate still runs its own): on macOS it runs three legs at once, the full suite with the GPUI and container tiers on the
Linux test host, the scenarios that build on Windows with the GPUI tier on the Windows test host (`HL_WINDOWS_HOST`,
compiled natively there, and only while that host runs neither Hyprlayer nor its server), and the full non-container
suite with the GPUI tier here. Each leg logs to `target/e2e-<platform>.log`, its reports land in
`target/e2e/platforms/<platform>/`, and the summary gives each platform's pass, fail or skip and its golden comparison
(one golden set: the harness scrubs Windows paths to match). `--skip-platform <p>` leaves a leg out and reports it
skipped, never passed; an unreachable host, or reports that did not all come back, fails its leg. Every leg takes
`--no-fail-fast` unless the args set it or `--max-fail`. `E2E_HOST=local` runs only this host's legs. The Windows leg first prunes its per-checkout dirs there whose worktree is archived or that sat idle for 3 days, lists any unknown entry beside them, and refuses to start under 40 GB free; `cargo xtask e2e prune-windows [--list]` runs or lists that prune by hand. `cargo xtask e2e list` prints the choice without running it. Both reuse a server built once per main
commit in `${XDG_CACHE_HOME:-~/.cache}/hyprlayer-e2e/server/` unless the branch changes the server's crates.
After merging main into a branch, rerun only the scenarios the conflicts touched; CI reruns the compile gate. Live checks
(verify-hyprlayer) drive only what the builder didn't capture; validators reuse the builder's parity captures.
Only one heavy job (full E2E, the container tier) runs at a time per host, across all agents.
A new scenario, or one that starts covering a new area, adds its lines to `affected.toml`.
The scenarios build into two test binaries, `e2e` and `e2e_gpui` (GPUI feature): each `tests/<scenario>.rs` is a
`mod <scenario>;` line in `tests/e2e.rs` or `tests/e2e_gpui.rs` (`cargo xtask lint` checks each is in exactly one), so
its tests are named `<scenario>::<test>`: select one with `cargo nextest run -p hyprlayer-e2e --test e2e -E
'test(/^<scenario>::/)'`, or a GPUI one with `cargo nextest run -p hyprlayer-e2e --features gpui --test e2e_gpui -E
'test(/^<scenario>::/)'`. Test builds (`[profile.test]`) keep line tables for the workspace's crates only, so a
debugger or backtrace in a test shows no file:line inside dependencies.
Cargo never removes a unit (`<profile>/build/<pkg>/<hash>/`) it built, and does not touch one it reuses, so
`cargo xtask gate` and `cargo xtask e2e` (on the test host too) run each cargo step through `cargo xtask prune-target`:
it reads cargo's JSON messages and records the units the step used, pass or fail, in `<build-dir>/hl-prune.json`, and
ends with a prune. A unit goes once each step that used it has since built in full without it, or has not run for 14
days; units no recorded step used stay. Of each crate's incremental dirs per profile it keeps the newest four, or as
many as its units in use, and any touched in the last hour; on macOS it also removes the `.rcgu.o` files no artifact
of their unit names, which `split-debuginfo=unpacked` leaves behind on each rebuild. It changes nothing while a cargo
build holds the dir or a recorded step (its build or its test run) holds `hl-prune.active`, and an unreadable
`hl-prune.json` stops it until that file is removed. A cargo or nextest typed by hand, outside xtask, holds no
`hl-prune.active`, so a prune can remove what it is running.

**What cleans up when.** `cargo xtask sweep --list` shows what would go now, and why.
- *A test ends, passes, fails or is killed:* its sandbox, its server and its container go. A `sandbox_keeper` process per
  sandbox does it for a killed test, and ends only what that test registered with it. `HYPRLAYER_E2E_KEEP=1` keeps the sandbox.
- *A run ends:* its copied servers go, on Windows its homes and temp files too, and in a throwaway copy (under a temp
  folder or `.claude/worktrees`) its build output.
- *Then the run sweeps the host it ran on,* and only for work that is finished. Build output of this repo goes once it sat
  idle: 1 hour in a throwaway copy, 12 hours in a worktree or `lead-scratch`. Docker target volumes labelled
  `hyprlayer.per-checkout` go a day after they were made when their worktree is archived, else after 7 days.
- *Always kept:* sources, reports, logs, hand-written files in `target/`, a build that a process or container uses or cargo
  has locked, a build with a file of another user in it, a build nothing proves is this repo's, and every build in a main
  checkout (its own `.git` folder, outside `lead-scratch`). No build goes while Docker runs but does not answer.
- *Only these sweep:* `cargo xtask e2e` (`affected`, `full`, `containers`, `smoke`) and `cargo xtask gate` when they end, and
  `cargo xtask sweep` by hand. No lint, build, test or script does. The Windows leg prunes its own dirs instead, before it starts.
- Each removal is printed with its size and kept in `${XDG_CACHE_HOME:-~/.cache}/hyprlayer-e2e/sweep.log`.
  `HYPRLAYER_SWEEP=list` only prints what would go and `off` removes nothing, for every command above, `prune-target` and
  `prune-windows`, on all three hosts. A test's own sandbox still goes: `HYPRLAYER_E2E_KEEP=1` keeps it.

**The test hosts.** Remote work goes to the Linux and Windows test hosts named in the untracked
`~/.config/hyprlayer-dev/hosts.env` (copy `scripts/hosts.env.example`; `scripts/hosts.sh` loads it, and the environment wins).
`cargo xtask lint` rejects private host, user and path names in tracked files.

**Docker: the Linux test host for tests, the Mac's Docker Desktop for release builds.** The gate, the
container tier (`cargo xtask e2e containers`), the verify skill's `container.sh` and `win-clippy` use the test host's
Docker. `eval "$(scripts/remote-host.sh env)"` points `docker` at it (x86_64) for the shell; `container.sh`
does it itself. `cargo xtask build <linux|windows>` and `cargo xtask smoke-linux`
use the Mac's local Docker Desktop (arm64, cross-compiling). The Windows release leg is the exception:
it compiles natively on the Windows test host over ssh (so gpui's shaders come from
fxc.exe) and only signs and packs in the container. With that host down the leg fails; nothing falls back to cargo-xwin.
A `-v` bind mount names a path on that host, so `scripts/remote-host.sh sync` copies the tree there first: git's
tracked and unignored files, pruning the rest except the host's own `target/`.
`scripts/remote-host.sh win-clippy [args]` runs Windows clippy (cargo-xwin) there.
`cargo xtask e2e smoke claude|codex|opencode|prompts [name…] [--exact] [--skip name]` runs hyprlayer-e2e's real-CLI driver and PTY prompt smokes there (`SMOKE_HOST=local` runs them
here). The test host's codex login is a free plan, so `HYPRLAYER_CODEX_MODEL` defaults to one it allows.
`prompts` never uses your own logins: claude and codex run on that host's test logins (verify-hyprlayer's `real-login.sh`, which
prints the steps when one is missing), opencode runs logged out and only when named, and agy is refused.

The klaw models live in `crates/hyprlayer-verify`, one module per protocol. `cargo xtask verify affected` runs those
whose code this branch changes (`crates/hyprlayer-verify/affected.toml`), on the machine you are on. Lint then wants each such
model changed, or a `Model-Reviewed: <area>: <why it still matches>` line in a commit message. Every new model is a klaw one, whatever a pstack skill suggests: `.claude/rules/formal-verification.md`
has the steps. nextest defaults to 8 threads (`-j` overrides), and the Windows leg of `e2e full` and the gate to 4, since its gpui scenarios miss timing guards on the VM at 8 (`HYPRLAYER_E2E_WINDOWS_THREADS` or `--test-threads` overrides): nextest's
`-j` is test threads, not build jobs, which are `--build-jobs` or `CARGO_BUILD_JOBS`; the gate sets
`CARGO_BUILD_JOBS` to half the cores unless it is set.

Every Rust build compiles `crates/ghostty-vt`, whose build script needs Zig 0.16.0:
`mise install` reads the pin in `mise.toml`, or set `ZIG` to the binary. The scripts that build Rust put the pinned
Zig first on PATH themselves (`scripts/zig.sh`), whatever the shell's default, and seed Zig's package cache from
`vendor/zig-pkg`, so the build fetches nothing. After updating `vendor/libghostty-vt`, run `scripts/vendor-zig-pkg.sh`.

When a clippy lint is wrong for the code, add `#[allow(clippy::...)]` with a comment saying why.

## Architecture

```
hyprlayer-models → hyprlayer-core → hyprlayer-server
 serde contracts    all logic,        one runtime,
                    HyprlayerRuntime  socket/SSH relay
                    facade                 ↕
hyprlayer-client → hyprlayer-ui → hyprlayer-desktop (hyprlayer-native)
 UI-free client     design system,  views, Query<K, T>, shell,
 logic & RPC        primitives      desktop integrations
```

`hyprlayer-proto` holds the wire protocol; `hyprlayer-e2e` drives the real server and GPUI client;
`hyprlayer-verify` holds models of the server's concurrent protocols and depends on none of them.
`hyprlayer-client` holds the desktop's UI-free client logic (supervisor, provisioning, hosts, ssh
sign-in, updater, paths); `hyprlayer-ui` holds the shared GPUI theme, primitives, icons, and terminal grid;
`hyprlayer-desktop` wires views, queries, and OS integrations. Cargo enforces one-way layering
(see `docs/adr/0013-gpui-desktop-client.md` and `.claude/rules/ia-vocabulary.md`; Claude Code loads rules
automatically, other agents should read them). `docs/architecture/rust-runtime-library.md` is the runtime API reference.

## Where things live

| If it... | Put it in... |
|---|---|
| Is a shared vocabulary type (Stage, Harness, DocType, PermissionMode) | `crates/hyprlayer-models/` or `crates/hyprlayer-core/src/docs/vocab.rs`, never re-declared |
| Is a shared UI primitive or visual convention (popover, dialog, row height, hover, type token) | `crates/hyprlayer-ui/` — check there, ADR-0006, and ADR-0013 before inventing one |
| Is an icon | `hyprlayer_ui::icon` (`IconName`): add a semantic key to its registry |
| Is UI-free client logic (connection, supervisor, hosts, ssh, updater, paths) | `crates/hyprlayer-client/src/` |
| Is a terminal/PTY grid or input encoder | `crates/hyprlayer-ui/src/terminal/` and `crates/hyprlayer-client/src/terminal/` |
| Is an agent-bundle (`~/.claude`) backup/restore/diff concern | `crates/hyprlayer-core/src/agent_bundle.rs`; its GitHub probe goes through `ProviderHttp` in `runtime/agents.rs` |
| Is a skill install, source, lock or link concern | `crates/hyprlayer-core/src/skill_sources/` via `SkillService` |
| Is a Hyprlayer Cloud account or sign-in concern | `crates/hyprlayer-core/src/account/` + `runtime/account.rs`, per `docs/adr/0011-cloud-account.md`; the loopback runs from `crates/hyprlayer-desktop/src/features/account/` |
| Is used by one feature / by two or more | `crates/hyprlayer-desktop/src/features/<feature>/` / graduate to `crates/hyprlayer-ui/` or `crates/hyprlayer-client/` |
| Is app routing, shell chrome, or query state | `crates/hyprlayer-desktop/src/{navigation,shell,state,events}.rs` |

## Making a change

**A new RPC command.** Put logic in a `hyprlayer-core` runtime service. Add a line to the
command table in `crates/hyprlayer-server/src/rpc.rs` and implement it in
`crates/hyprlayer-server/src/dispatch.rs`. Call it from `hyprlayer-desktop` through
`RpcClient::<command>(…)` (or `Query<K, T>` for cached reads).

**Server versioning.** Changes under `crates/hyprlayer-{server,core,models,proto}`
need a server version bump before release (`cargo xtask preflight` enforces it). Raise
`MIN_SERVER_VERSION` only when the app depends on the change;
`cargo xtask check-server-compat` (in `cargo xtask lint` and `cargo xtask gate`) fails when an
RPC the app calls is missing or different at `server-v<MIN_SERVER_VERSION>`. Its
fixtures run with `scripts/test-server-compat.sh`.

**Errors.** `CoreError` converts into the error envelope on its own; app-level
failures use the constructors in `crates/hyprlayer-client/src/error.rs`. A `remedy` of `None`
renders no call-to-action.

**Migrations.** `MIGRATIONS` in `crates/hyprlayer-core/src/store/migrations.rs` is
append-only, applied by `PRAGMA user_version`. Add a step; never edit a shipped one.

**Desktop state.** Shared server state goes through `Query<K, T>` entities in `crates/hyprlayer-desktop/src/state/`,
invalidated via `events::topics_for` on each `RuntimeEvent`. One-shot imperative calls (PTY attach, resize)
call `RpcClient` directly.

**A change users can see.** Run `.claude/skills/design-critic/SKILL.md` on its captures before the owner sees them.

**Tests.** Automated proof is the needed E2E scenarios, the live verify skills that drive the app
(`verify-hyprlayer`) and the klaw models (`crates/hyprlayer-verify`, run by `.claude/skills/verify-*`); there are no unit or crate tests, and
`cargo xtask lint` fails on any `#[test]`, `cfg(test)`, or `tests/` dir outside `crates/hyprlayer-e2e`.
A fix's proof is a scenario that fails without it, a klaw rule, or a live verify-hyprlayer check. A scenario
is needed when it is a user-facing surface's one smoke or guards a bug that shipped; add one only on those
terms. `crates/hyprlayer-e2e` runs the real `hyprlayer-server`
in a sandboxed profile (needs `git`; each sandbox runs the CLI release pinned by `CLI_VERSION` in
`crates/hyprlayer-e2e/src/cli_assets.rs`, seeded with that release's agent bundle, both fetched once per
version into `${XDG_CACHE_HOME:-~/.cache}/hyprlayer-e2e/cli/` and `cli-assets/` (keeping the newest three
versions); nothing in the build and test path runs `node`). Each
scenario writes `target/e2e/<scenario>/` and compares its `report.json` with
`crates/hyprlayer-e2e/golden/`: `HYPRLAYER_E2E_BLESS=1` rewrites a golden (review the
diff like code), `HYPRLAYER_E2E_KEEP=1` keeps the sandbox, and `HYPRLAYER_E2E_SERVER_BIN`
runs a prebuilt server instead of building one per test process (once per run under
nextest; the gate points it at its built server). The `--ignored` container
tier runs a Linux host in Docker over the same `ssh … relay` the desktop uses; the
desktop's own ssh sign-in (askpass prompts, shared connections) is `ssh_sign_in`, driven by the e2e crate's
`e2e-askpass` helper bin.
Under nextest a container test outside the `docker` test group in `.config/nextest.toml`
panics: that group caps how many share the Docker VM.

**Running it.** `cargo run -p hyprlayer-desktop --bin hyprlayer-native` (after building `hyprlayer-server`,
or `cargo xtask dev-install` to install `Hyprlayer Dev` from origin/main; `docs/DEVELOPMENT.md`). For isolated live
verification against a container server, follow `.claude/skills/verify-hyprlayer/SKILL.md`.

### Merging

A stack whose triggered klaw check passed at its tip, with the implementer's checks green, needs no
validator: the passing run is the validation. A small PR with no klaw trigger (a UI fix, a one-liner, a test
or docs cleanup) may merge once the Lead has read the diff and checked its logic. A larger change no klaw
check covers, or any PR the owner asks to have validated, needs a validator's `verdict: promote` for its
head. Once validated, no further approval is needed. `main` needs a PR and the `CLAAssistant`,
`Lint` and `Clippy` checks but no approving review.

Land it with `merge_line_join`. The queue combines the waiting PRs, runs the project's check once on the result, takes
out the one that breaks it, and merges the rest in order, stacks included. The squash commit is the PR's title and
description, so keep both fit for `main`'s history.

Merge by hand only what the queue can't take, such as a PR with no workstream or a host whose server has no queue. The
rest of this section is for that. Use plain `gh pr merge`, pinned to the validated head:

```sh
n=<PR number> sha=<validated head SHA> below=<validated head of the PR below, or origin/main>
gh pr merge $n --squash --match-head-commit $sha \
  --subject "$(gh pr view $n --json title --jq .title) (#$n)" \
  --body "$(git log --no-merges --format=%B $below..$sha)"
```

Keep attribution trailers and WIP or resume notes out of every commit, read the body before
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

`cargo xtask check-comments` (part of `cargo xtask lint`) fails on every comment line a branch adds to a Rust
file since its merge-base with origin/main, doc comments and trailing ones included, unless its comment block
starts with a marker: `// WHY:` for a platform or protocol constraint, `// SAFETY:` (or a `/// # Safety`
section) for a safety invariant, `// windows:` beside a `cfg` that leaves Windows out, the
`// server-compat: gated on <feature>` directive check-server-compat reads, `@generated` or
`SPDX-License-Identifier:`. A marker is the exception, so
write one only when a name or a type cannot carry the reason.

## Rules and what enforces them

| Rule | Enforced by |
|---|---|
| Formatted code | `cargo fmt --all --check` (the compile gate) |
| No warnings | clippy with `-D warnings` |
| No unit or crate tests | `cargo xtask lint` (check-no-unit-tests) |
| No private names, signing values, `thoughts/`, env or key files | `cargo xtask lint` (check-private) |
| No `thoughts/` or secrets in any commit of a PR | `Lint` in CI (gitleaks) |
| No comment without a `WHY:` / `SAFETY:` marker | `cargo xtask lint` (check-comments) |
| No new provider code in shared files (splits and reverts allowed; diffs `origin/$GITHUB_BASE_REF` in CI) | `cargo xtask lint` (check-providers) |
| No new provider-folder uses of shared app modules, `lib.rs` re-exports of them, or other providers | `cargo xtask lint` (check-provider-deps) |
| No new function over 100 lines (brace-to-brace), and no function over 100 lines gets longer (moves, renames and reverts allowed) | `cargo xtask lint` (check-fn-length) |
| `affected.toml` names real files and scenarios | `cargo xtask lint` (affected-map) |
| Every E2E platform gate names its blocker, and no item gate leaves a platform without assertions | `cargo xtask lint` (platform-gates) |
| The app's RPCs exist at `MIN_SERVER_VERSION` | `cargo xtask lint` (check-server-compat) |
| A server bump after a server change | `cargo xtask preflight` |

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

**Think before you type.** Name the values, the function that turns one into the next, and the one place that
decides. Then write it. Code that sets flags as it goes, nests three levels deep or runs past a screen is not
done: split it into small functions that return values. This holds for a bug fix too: leave the function you fix
in this style, and don't add another branch to a long one.

### Provider code stays with its provider

Shared code never asks which provider it runs. It asks what the provider can do, or calls it.

| If it is... | Put it in... |
|---|---|
| How one provider behaves: launch flags, wire format, hooks, its tool names, parsing its output | That provider's folder, `crates/hyprlayer-core/src/{claude,codex,opencode,antigravity}/`, behind a method of `AgentDriver` (`core/src/agent.rs`) |
| A fact about a provider that core or the desktop needs: its name, minimum version, whether it can be Lead | One method on `Harness` in `crates/hyprlayer-models/src/agent.rs`, with one `match` over all four |
| What a stage may do on a provider | `launch_policy` in `crates/hyprlayer-core/src/capability.rs` (ADR-0007) |

- No `harness == Harness::X` and no `match harness` in any other file, except the one that builds the driver.
  `runtime/`, `settings.rs`, `agent_protections.rs`, the server's `dispatch.rs` and `hook.rs`, and the desktop's
  views are shared.
- **The crate test:** every provider folder must be able to compile as its own crate, never adding uses of
  `crate::{runtime,store,settings,index,skills,chat_agent}` or another provider's folder. Pass what it needs
  as an argument, or move the shared part to neutral code.
- A new fact is one new method, and every caller uses it. The same question asked in two files is the sign that
  the method is missing.
- Write each `match` over providers without `_`, so a fifth provider fails to compile until someone answers for it.
- A shared file you touch that already breaks this: move the part you change, and name the rest in your report.

```rust
// before, in a shared file
let always_ask = if harness == Harness::Opencode { opencode_rule_asks(ask) } else { false };
// after: each driver answers for itself
let always_ask = driver.rule_asks(ask);
```

## ADRs

The decisions in `docs/adr/` are binding. They are long, so they are not loaded
automatically: **read the relevant ADR before changing its area.**

| ADR | Read before touching | The rule in one line |
|---|---|---|
| 0001 | workspace layout, CLI config types | CLI config types are re-declared in `core/src/config/types.rs`, not imported; E2E scenarios are the only Rust tests |
| 0002 | anything that reads or writes the CLI's `config.json` | The CLI is its only writer; the app reads, watches, and mutates through CLI commands (two named exceptions) |
| 0004 | closed-vocabulary enums, naming | Vocabulary enums live in Rust (`hyprlayer-models` / `hyprlayer-core`) with serde; commands are `domain_verb`, PTY commands `pty_*` |
| 0005 | git operations | git2 for local reads; the system `git` binary (`git_in`) for anything touching a remote |
| 0006 | UI styling: dialogs, rows, hover, menus, type scale, icons | Semantic rules (dialog sizes, row tiers, hover, `Popover`, named type tokens, icon keys) live in `hyprlayer-ui` (CSS-only rules are history) |
| 0007 | stage guardrails, harness launch policy, codex | `capability::launch_policy` is the single stage → harness mapping; codex floor is 0.155.1 |
| 0008 | crate boundaries, runtime facade, core hermeticity | No desktop framework in core; no HTTP client or `Db` handle in the shell; core reads no ambient env/home paths |
| 0009 | `hyprlayer-server`, RPC, remote hosts, server versioning | The runtime runs in the server; the desktop is always a client |
| 0010 | skill installs, skill stores, skills.lock | Installed skills live in app-owned stores reached by per-skill links; the CLI must not claim them |
| 0011 | Cloud sign-in, `account.json`, the Cognito pools | The server holds the session and the PKCE verifier; the desktop only runs the loopback and the browser; the pool follows the build profile |
| 0012 | hand-run tests that open, merge or close real PRs | Run them in the private live-test repo (`HL_LIVE_TESTS_REPO` in hosts.env) via the dev instance, never against a real project |
| 0013 | `hyprlayer-ui`, `hyprlayer-desktop`, the GPUI pins, the drive bridge | `gpui-component`, `gpui-pre` and `gpui-pre-platform` move together on `=` pins; `hyprlayer-client → hyprlayer-ui → hyprlayer-desktop`; `hyprlayer-native` ignores `HYPRLAYER_APP_*_DIR` |
