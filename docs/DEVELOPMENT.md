# Development

Read [AGENTS.md](../AGENTS.md) for the architecture and the checks to run before
pushing.

Prerequisites: Rust (pinned in `rust-toolchain.toml`), Zig 0.16.0 (pinned in
`mise.toml`; `mise install` fetches it), and platform graphics/build deps (Xcode
Command Line Tools on macOS; Vulkan/Wayland/X11 dev libraries on Linux; Visual
Studio Build Tools with the C++ workload on Windows).

```sh
cargo build -p hyprlayer-server -p hyprlayer-desktop   # build server + GPUI desktop
cargo run -p hyprlayer-desktop --bin hyprlayer-native  # run the desktop app (debug)

cargo nextest run -p hyprlayer-e2e                     # the E2E scenarios, the only Rust tests kept
cargo fmt --all --check && cargo clippy --workspace --all-targets --features hyprlayer-e2e/gpui -- -D warnings
cargo xtask lint                                       # unit-test, private-names, affected-map, server-compat checks
```

To exercise the app against real data, install the hyprlayer CLI and initialize
a repository:

```sh
brew install brightblock/tap/hyprlayer   # or scoop/winget on Windows
cd ~/code/your-repo && hyprlayer thoughts init
```

## Dogfooding `main`

"Hyprlayer Dev" is a release-profile build of `origin/main` (the GPUI desktop in
`crates/hyprlayer-desktop`) that installs beside the released app under its own
identifier (`ai.brightblock.hyprlayer.main`) — its own database, settings and
launcher entry, so the two never collide. Run it from any checkout of this repo:

```sh
gh repo clone BrightBlock/hyprlayer-app && cd hyprlayer-app   # once, if you have no checkout
cargo xtask dev-install
```

It builds in its own clone under the cache dir (`~/.cache/hyprlayer-dev/src`,
`%USERPROFILE%\.hyprlayer-dev\src` on Windows), cloned from the checkout you run it in
and fetching from its origin, so it can run while you have uncommitted work. Rerun the
same command to update (it no-ops if `main` has not moved); pass `--uninstall` to remove
it, `--ref <ref>` to build something else, and `cargo xtask dev-install --help` for the
rest of the flags. Prerequisites are git, cargo and Zig — no Node, pnpm, or signing
credentials.

`--remote <ssh-host>` (Linux and macOS) also puts the same commit's server on a
Linux host as that host's server for the dev profile. The host fetches the commit
into its own build clone and runs `cargo xtask dev-install --server-only`, which builds
and installs only `~/.local/bin/hyprlayer-server`. The host's ssh alias must pin the
dev profile.

| Platform | Installs |
| --- | --- |
| Linux | `~/.local/lib/hyprlayer-dev/` (the app and its server), a `Hyprlayer-Dev` link in `~/.local/bin`, a launcher entry and icons. Window class `Hyprlayer-Debug-main`. |
| macOS | `~/Applications/Hyprlayer Dev.app`, signed ad hoc, bundle id `ai.brightblock.hyprlayer.main`, built for this Mac's arch |
| Windows | `%LOCALAPPDATA%\Programs\Hyprlayer-Dev\`, a "Hyprlayer Dev" Start-menu shortcut and the AUMID `ai.brightblock.hyprlayer.main` (`scripts/dev-install/windows.ps1` makes the shortcut) |

It is a build without the `packaged` feature, so it never checks for updates and
never updates the server on its own. The build bakes in the profile through
`HYPRLAYER_DESKTOP_IDENTIFIER`. Every name comes from
`packaging/desktop/names.dev.env`, read over the release's `names.env`. macOS
builds through the commit's own `cargo xtask build-macos --dev`, Linux and Windows
with the two release builds `scripts/desktop/compile.sh` describes, and versions carry
a `+dev.<count>.<sha>` stamp.

To try a server change against an installed app before it ships, `cargo xtask
stage-server` builds this tree's `hyprlayer-server` and seeds the app's server
cache with it (`--help` lists the targets).

See [RELEASING-desktop.md](RELEASING-desktop.md) for how releases and in-app updates are published.
