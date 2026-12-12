# Development

Read [AGENTS.md](../AGENTS.md) for the architecture and the checks to run before
pushing.

Prerequisites: Rust (stable), Node 22+, pnpm 11+, Zig 0.16.0 (pinned in
`mise.toml`; `mise install` fetches it), and the
[Tauri platform deps](https://tauri.app/start/prerequisites/).

```sh
pnpm install
pnpm tauri dev          # run the app (debug)

cargo nextest run -p hyprlayer-e2e                  # the E2E scenarios, the only Rust tests kept
cargo run -p hyprlayer-app --example export_bindings  # regenerates src/lib/bindings.ts
pnpm typecheck && pnpm lint                          # frontend checks; lint also rejects unit tests
pnpm tauri build        # production bundle
```

To exercise the app against real data, install the hyprlayer CLI and initialize
a repository:

```sh
brew install brightblock/tap/hyprlayer   # or scoop/winget on Windows
cd ~/code/your-repo && hyprlayer thoughts init
```

## Dogfooding `main`

"Hyprlayer Dev" is a release-profile build of `origin/main` that installs beside
the released app under its own identifier — its own database, settings and
launcher entry, so the two never collide. It needs no checkout: anyone with
access to this repo can run it straight from GitHub, where `gh` supplies the
auth.

```sh
bash <(gh api repos/BrightBlock/hyprlayer-app/contents/scripts/dev-install-linux.sh \
         -H 'Accept: application/vnd.github.raw')     # macos: dev-install-macos.sh
```

```powershell
& ([scriptblock]::Create((gh api repos/BrightBlock/hyprlayer-app/contents/scripts/dev-install-windows.ps1 -H 'Accept: application/vnd.github.raw' | Out-String)))
```

It builds in a throwaway clone under the cache dir, so it can run while you have
uncommitted work. Rerun the same command to update (it no-ops if `main` has not
moved); pass `--uninstall` / `-Uninstall` to remove it, `--help` for the rest of
the flags. Prerequisites are the full build toolchain above — no signing or
publish credentials.

`--remote <ssh-host>` (Linux and macOS) also puts the same commit's server on a
Linux host as that host's server for the dev profile. The host runs
`dev-install-linux.sh --server-only`, which builds and installs only
`~/.local/bin/hyprlayer-server`: no pnpm, frontend or desktop app, so the host
needs only git, cargo and Zig. The host's ssh alias must pin the dev profile.

### The GPUI desktop

`--gpui` (`-Gpui` on Windows) builds and installs the GPUI desktop
(`crates/hyprlayer-desktop`) from the same clone instead of the Tauri app.
It installs beside both the release and the Tauri dev install, and it runs on
the Tauri dev install's profile, `ai.brightblock.hyprlayer.main`, so the two dev
clients share one server, its sessions and its hosts. It needs git, cargo and
Zig, but not pnpm or node.

```sh
scripts/dev-install-linux.sh --gpui      # or the gh api one-liner above, with --gpui
scripts/dev-install-macos.sh --gpui
scripts/dev-install-linux.sh --gpui --uninstall
```

```powershell
& ([scriptblock]::Create((gh api repos/BrightBlock/hyprlayer-app/contents/scripts/dev-install-windows.ps1 -H 'Accept: application/vnd.github.raw' | Out-String))) -Gpui
```

| Platform | Installs |
| --- | --- |
| Linux | `~/.local/lib/hyprlayer-dev-gpui/` (the app and its server), a `Hyprlayer-Dev-GPUI` link in `~/.local/bin`, a launcher entry and icons. Window class `Hyprlayer-Debug-main`. |
| macOS | `~/Applications/Hyprlayer Dev GPUI.app`, signed ad hoc, bundle id `ai.brightblock.hyprlayer.main.gpui`, built for this Mac's arch |
| Windows | `%LOCALAPPDATA%\Programs\Hyprlayer-Dev-GPUI\`, a "Hyprlayer Dev GPUI" Start-menu shortcut and the AUMID `ai.brightblock.hyprlayer.main` |

It is a build without the `packaged` feature, so it never checks for updates and
never updates the server on its own. The build bakes in the profile through
`HYPRLAYER_DESKTOP_IDENTIFIER`. Every name comes from
`packaging/desktop/names.dev.env`, read over the release's `names.env`. macOS
builds through `scripts/desktop/build-macos.sh --dev`, Linux through
`scripts/desktop/compile.sh`, and the versions take the same `+dev.<count>.<sha>`
stamp as the Tauri dev install (`scripts/desktop/dev-version.sh`).
`--remote` and `--restart-when-idle` work as they do for the Tauri app. The
"GPUI" names last only while both apps exist: when the Tauri app is deleted,
the GPUI install takes over the "Hyprlayer Dev" names and `--gpui` goes away.

See [RELEASING.md](RELEASING.md) for how releases and in-app updates are published.
