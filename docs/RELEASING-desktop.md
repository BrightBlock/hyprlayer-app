# Releasing the desktop app

The GPUI desktop (`crates/hyprlayer-desktop`) replaces the Tauri app under the Tauri app's names: the same
bundle id, install dirs, Linux package, AUR package, cask and `updates/latest.json`. Its first stable
release is the switch. Tauri users update to it through their own updater or package manager, with no
bridge release. Tauri 0.9.4 adds the way to try its release candidates early: the Dev channel in its
settings reads `rc.json`, so publish 0.9.4 before the first rc. Every user-facing name lives in
`packaging/desktop/names.env`.

Two scripts do the work, both from the release Mac:

```
scripts/desktop/release.sh rc        # check, set the version, commit and tag locally
scripts/desktop/publish.sh --dry-run # rehearse: builds, renders, pushes nothing
scripts/desktop/publish.sh           # build, sign, publish
```

**After the first desktop stable, never run `scripts/release.sh` or `scripts/release-local.sh`.** They
would publish a Tauri build to `updates/latest.json`. `scripts/release.sh` refuses once a `v*` tag at or
above 0.10.0 exists, and `release-local.sh` only publishes a tag `release.sh` made.

## Versions and channels

The desktop crate has its own version line, apart from the workspace's, starting at `0.10.0-rc.1`.
Tags are `v<version>`, shared with the Tauri line's past tags, and the newest one decides the next cut.

| Where | A release candidate is spelled |
| --- | --- |
| Tags, manifests, `Info.plist`, asset names | `0.10.0-rc.1` |
| deb and rpm | `0.10.0~rc.1`, which sorts below `0.10.0` |
| AUR `pkgver` | `0.10.0rc1` |
| NSIS `VIProductVersion` | `0.10.0.0` |

A point release of a candidate, `0.10.0-rc.3.1`, sorts between `rc.3` and `rc.4` and is an rc everywhere
(deb `0.10.0~rc.3.1`, AUR `0.10.0rc3.1`); cut it by name: `release.sh 0.10.0-rc.3.1`.

`scripts/desktop/version.sh` owns these spellings and the asset names; `version.test.sh` checks them.

A stable release writes `updates/latest.json`; a release candidate writes `updates/rc.json`. The app on
the rc channel (Dev in the app) reads both and offers the greater, so stable never has to touch `rc.json`. Publishing
never moves a manifest down: it refuses a version below the live one, and the same version again is a re-run.
Only [retracting a release](#retracting-a-release) does.

| Install | Stable | Release candidates |
| --- | --- | --- |
| macOS, Windows | updates in the app | the Dev channel in Settings → General → Updates |
| AUR | `hyprlayer-desktop-bin` | `hyprlayer-desktop-rc-bin`, which also gets every stable |
| deb, rpm | the release's package | the prerelease's package |
| Homebrew | `hyprlayer-desktop` cask | none |

## Cutting a release

```sh
scripts/desktop/release.sh rc       # 0.9.3 → 0.10.0-rc.1, or 0.10.0-rc.1 → 0.10.0-rc.2
scripts/desktop/release.sh promote  # 0.10.0-rc.2 → 0.10.0
scripts/desktop/release.sh patch    # 0.10.0 → 0.10.1 (minor and major as usual)
scripts/desktop/release.sh 0.11.0-rc.1
```

It runs from main with a clean tree (apart from `changelog.json`), and HEAD must be `origin/main` after a
fetch, so a release that was cut but never published has to be published first. It refuses:

- `patch`, `minor` or `major` while the newest tag is a release candidate: promote it or cut another rc;
- `promote` when anything besides `changelog.json`, the desktop's `Cargo.toml` and `Cargo.lock` changed
  since the rc tag, since a promoted build must be the code that was tested;
- a server whose code changed since its `server-v` tag without a version bump, or a server version that is
  a release candidate.

`changelog.json` needs an entry for the new version with a `summary` and at least one note. When it lacks
one, `scripts/changelog-entry.mjs` has `claude -p` draft it from the commit messages since the newest tag,
with the two entries before it as examples. On `promote` it condenses the rc entries instead. In a terminal
the draft is written to `changelog.json` and the cut stops: edit it, then re-run. If `claude` fails there,
you get a blank stub to fill in (on `promote`, the newest rc's summary and every rc's notes).

### Headless

```sh
scripts/desktop/release.sh --yes rc
scripts/desktop/publish.sh --yes
```

`publish.sh` asks before its first push, so with stdin that is not a terminal it stops at once without
`--yes`. For `release.sh`, `--yes`, or stdin that is not a terminal, cuts without stopping, so **the changelog entry is AI-written and
nobody reviews it before it ships**. The log prints the entry. An entry you already wrote is used as it is.
If `claude` is missing, fails, times out or returns an unusable reply, the cut stops and `changelog.json`
is left alone. The CLI has to be signed in where the script runs. The model is `sonnet`; `CHANGELOG_MODEL`
picks another.

To see a draft without cutting anything:

```sh
node scripts/changelog-entry.mjs 9.9.9 --since v0.9.4 --dry-run   # add --promote to condense rc entries
```

Then it runs `check-server-compat.mjs` and the gate, `scripts/desktop/gate.sh`: `cargo fmt --check`,
clippy and nextest for `hyprlayer-client`, `hyprlayer-ui` and `hyprlayer-desktop`, a `packaged` build check,
the GPUI E2E scenarios, and `scripts/gate-tests.sh`, the server's Rust tests (server, core, client, E2E and
the container tier, so it needs Docker; Tauri stays out). One gate runs per host at a time: a second one
exits at once with the running gate's pid; re-run it once that gate finishes. On the Mac the gate runs on the Linux test host (`GATE_HOST=local` runs it
here). `RELEASE_SKIP_CHECKS=1` skips the gate but not the compat check.

Last, it sets the version in `crates/hyprlayer-desktop/Cargo.toml` and `Cargo.lock`, commits
`release: v<version>` and tags it. Nothing is pushed.

## Server releases

The desktop pipeline owns `server-v*` now that Tauri releases stop. The server keeps its own version
(ADR-0009) and never takes a release candidate. When `crates/hyprlayer-server`'s version has no tag yet,
`release.sh` tags `server-v<version>` on the release commit. That release, rc or stable, then publishes the
server's GitHub release (never marked latest) with all three binaries and `hyprlayer-server-sha256sums.txt`,
since remote provisioning downloads from it.

The Homebrew formula and `hyprlayer-server-bin` move only on a stable release, and only when the server is
newer than theirs. Their checksums come from the published `hyprlayer-server-sha256sums.txt`, not from the
build at hand, so a stable release whose server first shipped in an rc points at the rc's binaries.

## Publishing

`scripts/desktop/publish.sh` publishes the release tagged at HEAD, in this order:

1. builds the Linux leg in its container from `git archive HEAD`, and the Windows leg from the same archive,
   compiled natively on the Windows build host over ssh and then signed and packed in its container
   ([RELEASING.md](RELEASING.md#build-containers)). It builds the macOS leg here, Developer ID signed, with the app and the dmg
   each notarized and stapled (`scripts/desktop/build-{linux,windows,macos}.sh`);
2. minisigns the updater tarball and the setup exe with `pnpm exec tauri signer sign`, and stops if the
   key is not the one the apps trust;
3. writes `updates/latest.json` or `updates/rc.json` and `changelog.json` into a clone of the website, and
   builds the site with them;
4. pushes main, the tag and a new `server-v` tag;
5. creates the GitHub release (`--prerelease` for an rc), and the server's when it is new;
6. checks every asset URL;
7. pushes the website, then waits for the live manifest to serve the new version;
8. on a stable release, renders the cask and moves the server's formula when its server is newer;
9. pushes the AUR packages: an rc goes to `hyprlayer-desktop-rc-bin`, a stable release to both, plus
   `hyprlayer-server-bin` when its server is newer.

It needs Docker, the Windows build host reachable over ssh (`HYPRLAYER_WIN_BUILD_HOST`, default
`HL_WINDOWS_HOST`), Node with npm, gh signed in, the AUR ssh key loaded, and:

| Variable | What |
| --- | --- |
| `APPLE_SIGNING_IDENTITY` | the Developer ID Application identity `release-local.sh` uses |
| `APPLE_API_KEY`, `APPLE_API_ISSUER`, `APPLE_API_KEY_PATH` | the notary API key |
| `TAURI_SIGNING_PRIVATE_KEY_PATH` or `TAURI_SIGNING_PRIVATE_KEY` | the updater key, as a file or as its text; `~/.tauri/hyprlayer_updater.key` by default, and the path wins when both are set |
| `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`, `HYPRLAYER_SIGNING_ENDPOINT`, `HYPRLAYER_SIGNING_ACCOUNT`, `HYPRLAYER_SIGNING_PROFILE` | all six Authenticode-sign the Windows build; a stable release needs them ([setup](RELEASING.md#windows-authenticode-through-azure-artifact-signing)) |

Each step leaves a target that is already current alone. A build is reused while
`target/desktop-release/<platform>/.source` matches the version, tree, features and signing (`--rebuild`
ignores it). A signature is reused while the file and key are the same. A GitHub release only gets the
assets it lacks or holds with other bytes, and its notes body is rewritten when it differs, which replaces
edits made on GitHub. A manifest re-published at the same version keeps its first
`pub_date`. So a publish that failed halfway is re-run as is.

The manifest's platforms are `darwin-aarch64` and `windows-x86_64` with their signatures, and
`linux-x86_64-deb` and `linux-x86_64-rpm`, which the app reads for its update notice. The Linux entries
carry an empty `signature`: Tauri's updater rejects a whole manifest with any platform lacking one, and
Tauri builds read `latest.json` until their users move over.

**Windows signing.** With none of the six variables set, a release candidate builds Windows unsigned and
warns. A stable release stops before building anything, because everyone on Windows would update to a build
SmartScreen cannot name. To ship a stable one unsigned on purpose, run with
`HYPRLAYER_ALLOW_UNSIGNED_WINDOWS=1`; it prints a warning banner. A dry run of a stable release only warns
that the real one would refuse. Setting some of the six and not the rest always stops.

On macOS, `publish.sh` adds Docker Desktop's bin directory to `PATH`, since an ssh session lacks it and
Docker then cannot find its credential helper.

### The website

The website is a separate repo that Vercel builds on every push, so a build that fails there means the new
manifest never deploys. `publish.sh` therefore builds the commit it is about to push (`npm run build`, after
`npm ci` when the lockfile or Node changed) before anything is public, and stops with the build's last lines
if it fails. The build runs in `~/.cache/hyprlayer-release/site` (under `XDG_CACHE_HOME` when set), which
keeps `node_modules` between runs.

After the push it polls the manifest the apps read (`DEFAULT_BASE` in
`crates/hyprlayer-client/src/update/mod.rs`) for five minutes (`HYPRLAYER_DEPLOY_TIMEOUT`, in seconds),
until it serves the pushed file byte for byte, so an older copy of the same version does not pass.
If it never does, it stops with "the website didn't deploy: check Vercel". Fix the
deployment, then re-run `publish.sh`: it picks up where it stopped. `scripts/desktop/site.test.sh` checks
both steps.

### Rehearsing

```sh
scripts/desktop/publish.sh --dry-run [--fixtures <dir>] [--sign-key <throwaway key>]
```

A dry run needs no tag or release credentials (with the Windows signing variables set, it does
sign the Windows build). It needs the network only for what is not cached yet, such as the website's
dependencies. It builds HEAD (ad hoc on macOS; on Linux it needs a
macOS build of the same tree already in `target/desktop-release/macos`) and runs every step against
scratch copies of the website, tap and AUR repos under `target/desktop-release/publish/`, printing each
push, upload and URL check it skips. Each copy is a git repo whose last commit is what a real run would
push. `--fixtures <dir>` seeds them from `<dir>/site`, `<dir>/tap` and `<dir>/aur/<package>`, and the
server's published checksums from `<dir>/server-sums.txt`. `--sign-key` signs with a throwaway key
(`pnpm exec tauri signer generate`); without it the manifest says `unsigned dry run`. A dry run never
reads the release key. The website is built only when `<dir>/site` holds its source; copy a clone of it
there.

### Smoke tests

`scripts/desktop/publish.sh --smoke` install-tests what it built before it asks to publish; with
`--dry-run` it tests without publishing. The Windows test host is checked before anything builds.

- **Linux** (`scripts/desktop/smoke-linux.sh`, Docker only): installs the deb on Ubuntu 24.04 and
  Debian 13, the rpm on Fedora and the rc AUR package on Arch, and checks the `/usr/bin` links, the
  libraries, the server and `install-source`. On Arch it also launches the app under Xvfb with software
  Vulkan until it reaches its server.
- **Windows** (`scripts/builders/smoke/windows.sh --desktop`, on `HL_WINDOWS_HOST`): installs, launches,
  checks the toast AUMID and the server connection, uninstalls, and puts back the host's install and
  profile, as [RELEASING.md](RELEASING.md#smoke-tests---smoke) describes. A signed build must also show a
  valid, timestamped signature on the setup exe, the app, the server and the uninstaller, from a
  certificate named `HYPRLAYER_SIGNING_PUBLISHER`.

## Retracting a release

```sh
scripts/desktop/retract.sh 0.10.1       # latest.json back to the stable before it
scripts/desktop/retract.sh 0.10.1-rc.2  # rc.json back to the candidate before it
```

Only the release a manifest is serving can be retracted. The script needs gh with access to the website,
Node, and this repo (it reads origin's tags). It:

1. takes the previous release's manifest from the website's git history, byte for byte, so nothing is built
   or signed again, and checks that its assets are still downloadable. The first release candidate has none
   before it, so `rc.json` is removed;
2. drops the retracted version from the website's `changelog.json`, which the home page banner and Tauri's
   Linux builds read, and adds it to `updates/retracted.json`. The repo's `changelog.json` is history and
   stays as it is: `publish.sh` leaves retracted entries out of what it uploads, and refuses to publish a
   retracted version again;
3. builds the site, asks, pushes, and waits for the live manifest. `--yes` skips the question. Without npm
   it warns and pushes the site unbuilt, so a retract does not wait for a Node setup; the live check still
   catches a failed deployment.

**Retract the candidate too.** A promoted release is its last candidate's code, and the Dev channel still
reads `rc.json`. When that still offers a candidate of the stable version you retract, the script says so and
prints the command. It leaves the decision to you.

It goes back one good release and no further: the manifest's history and the release tags on origin must name
the same previous release. If they differ because a tagged release never reached the manifest (a publish that
stopped halfway), or must not come back, pass `--skip <version>`. A run whose push succeeded and whose
deployment did not is re-run as is.

**Nobody is downgraded.** Every app installs only a version above its own: the GPUI client
(`hyprlayer-client`'s `update/offer.rs`), Tauri's updater on macOS and Windows, and Tauri's Linux builds
reading the changelog. An app already on the retracted release sees the lower manifest and reports it is up
to date. A removed `rc.json` reads as no candidate. An app that had already found the retracted release can
still install it until it checks again. So retracting stops the spread; **to fix those who have it, publish a
higher version.** Cut it from the fix, and do not `promote` a retracted candidate.

The script only moves the website. For the rest:

- **GitHub:** `gh release edit v<retracted> --prerelease --latest=false`, and for a stable release
  `gh release edit v<previous> --latest`, since the website's download link is the latest release.
- **AUR and Homebrew:** revert the retracted release's commit in the package's AUR repo, and for a stable
  release the cask's commit in the tap, then push. New installs get the previous release; installed ones are
  not downgraded.

Rehearse against a full clone of the website (not `--depth 1`), with nothing pushed:

```sh
scripts/desktop/retract.sh --dry-run --fixtures <dir> <version>   # <dir>/site is the clone
```

`<dir>/tags.txt`, one tag per line, replaces this repo's tags. `scripts/desktop/retract.test.sh` checks the
rules above on a scratch website.

## The switch from Tauri

What each Tauri install does at the first desktop stable:

| Install | What happens |
| --- | --- |
| macOS | Tauri's updater reads `latest.json`, unpacks the tarball over `Hyprlayer.app` and relaunches `Contents/MacOS/Hyprlayer`, which is now the GPUI binary. Same bundle id and team, so permissions carry over. |
| Windows | Tauri's updater runs the setup exe with `/P /R /UPDATE /ARGS …`. The installer waits for `Hyprlayer.exe` to exit, installs over Tauri's dir and uninstall key, and relaunches. The GPUI updater runs it with the same flags. |
| deb, rpm | Package `hyprlayer` upgrades in place: `/usr/bin/hyprlayer-server` and the Tauri desktop file go, `/usr/bin/Hyprlayer` stays as a link. |
| AUR | `paru -Syu` takes the new `hyprlayer-desktop-bin`, which no longer conflicts with `hyprlayer-server`. |
| Homebrew | The cask keeps `app "Hyprlayer.app"`, with `auto_updates true`. |

Settings, projects, hosts and the running server carry over, since both apps use the same per-identifier
dirs. The webview's own state (theme, zoom, dismissed tours) does not, and the release notes should say so.

The first stable publish rewrites the cask from the template and empties `hyprlayer-desktop-bin`'s AUR
repo of the Tauri package's unit file. The first rc publish creates `hyprlayer-desktop-rc-bin` on the AUR.

Not testable before the real release: Tauri's own updater installing the GPUI build from the live
`latest.json` (its endpoint and key are compiled in), notarization, and permissions carrying over on a
signed bundle.
