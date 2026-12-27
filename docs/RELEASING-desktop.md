# Releasing the desktop app

The GPUI desktop (`crates/hyprlayer-desktop`) ships under the product names in
`packaging/desktop/names.env`: the same bundle id, install dirs, Linux package, AUR package,
cask, and `updates/latest.json` used by 0.9.x installs so existing users upgrade in place
through their updater or package manager. Every user-facing name lives in
`packaging/desktop/names.env`.

One command does the work, from the release Mac, in a terminal or over plain ssh:

```
cargo xtask preflight rc            # every check, in seconds; nothing starts
cargo xtask --dry-run release rc    # the whole plan, each command it would run; changes nothing
cargo xtask release rc              # preflight, cut, gate, build, sign, notarize, publish
cargo xtask release resume          # carry on a release that stopped, from the phase it stopped in
```

`cargo xtask help` lists every command and every variable it reads. The one-time setup of the Mac is
[Release configuration](#release-configuration).

## Versions and channels

The desktop crate has its own version line, apart from the workspace's, starting at `0.10.0-rc.1`.
Tags are `v<version>`, continuing from the 0.9.x tags, and the newest one decides the next cut.

| Where | A release candidate is spelled |
| --- | --- |
| Tags, manifests, `Info.plist`, asset names | `0.10.0-rc.1` |
| deb and rpm | `0.10.0~rc.1`, which sorts below `0.10.0` |
| AUR `pkgver` | `0.10.0rc1` |
| NSIS `VIProductVersion` | `0.10.0.0` |

A point release of a candidate, `0.10.0-rc.3.1`, sorts between `rc.3` and `rc.4` and is an rc everywhere
(deb `0.10.0~rc.3.1`, AUR `0.10.0rc3.1`); cut it by name: `cargo xtask release 0.10.0-rc.3.1`.

`xtask/src/version.rs` owns these spellings and the asset names; `scripts/desktop/version.sh` repeats them
for the builder containers, which have no xtask.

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
cargo xtask release rc       # 0.9.3 → 0.10.0-rc.1, or 0.10.0-rc.1 → 0.10.0-rc.2
cargo xtask release promote  # 0.10.0-rc.2 → 0.10.0
cargo xtask release patch    # 0.10.0 → 0.10.1 (minor and major as usual)
cargo xtask release 0.11.0-rc.1
```

First comes the preflight (`cargo xtask preflight <bump>` runs it alone). It checks, in a few seconds and
before anything long starts: a clean main at `origin/main`, the version form and bump rules, the changelog
entry, the server-version rule, the gate's record for the commit, a staged dev server in the release
profile's cache, free disk, Docker, the release config, gh's token and push access to the releases, website
and tap repos, the AUR key, the release keychain (a real codesign probe), the notary key (`notarytool
history`), the updater key, and the Windows build host. Each failure prints its fix; any failure stops the
release with nothing started. The Windows host is only checked: the release never starts it.

It runs from main with a clean tree (apart from `changelog.json`), and HEAD must be `origin/main` after a
fetch, so a release that was cut but never published has to be resumed or discarded first. It refuses:

- `patch`, `minor` or `major` while the newest tag is a release candidate: promote it or cut another rc;
- `promote` when anything besides `changelog.json`, the desktop's `Cargo.toml` and `Cargo.lock` changed
  since the rc tag, since a promoted build must be the code that was tested;
- a server whose code changed since its `server-v` tag without a version bump, or a server version that is
  a release candidate.

`changelog.json` needs an entry for the new version with a `summary` and at least one note. An entry has
these parts:

- `summary`: one or two sentences opening "This release …". The GitHub release, the website's
  `/releases/<version>` page and the Discord post lead with it.
- `headline` and `accent`: the two lines of the release's link-preview card, read as one sentence
  ("Hyprlayer is now" / "a native desktop app."), 24 characters each at most. The app's What's new card
  is titled with them; an entry without them is titled with its summary.
- `improvements` and `fixes`: short lines that start with a verb ("Add …", "Fix …", "Keep …"), with no
  author credits or pull request numbers. Settings › About lists them under those two headings.
- `notes`: the improvements, then the fixes, as one list. The website, the update manifest and older apps
  read only this, so it stays; an entry from before the split has only `summary` and `notes`.

When it lacks one, `cargo xtask changelog-entry` has `claude -p` draft it from the commit messages since the
newest tag, with the two entries before it as examples (split ones first). A reply that breaks a rule (the
summary's opening or length, a card line over 24 characters, more than 20 lines, a credit) is sent back to
`claude` once with the reason, then rejected. On `promote` it condenses the rc entries instead. The draft is
kept out of the tree, in `target/desktop-release/changelog/<version>.json` with the commit it was drafted
from, and the cut inserts it into `changelog.json` only when it commits, as a new first entry with every
other byte of the file left as it was. A run that stops before then (a failed gate, say) leaves the tree
clean, so `git pull --ff-only` works. The next run for the same version reuses the kept draft when HEAD is
still its commit, and drafts again when main moved, since the kept one misses the new commits; the old one
is moved to `<version>.json.old`. In a terminal the cut stops after a fresh draft: edit the kept file (or
write the entry in `changelog.json` instead), then re-run. If `claude` fails there, the kept file is a blank
stub to fill in (on `promote`, the newest rc's summary and every rc's improvements and fixes, with an
older rc's notes under improvements to sort). `claude` is found on PATH, or
in `~/.local/bin/claude`, where its installer puts it and which a plain ssh session's PATH often lacks.

### Headless

```sh
cargo xtask release --yes rc
```

The release asks before its first push, so with stdin that is not a terminal it stops at once without
`--yes`. With `--yes`, or stdin that is not a terminal, the cut does not stop for the changelog either, so
**the changelog entry is AI-written and nobody reviews it before it ships**. The log prints the entry. An entry you already wrote is used as it is.
If `claude` is missing, fails, times out or returns an unusable reply, the cut stops and nothing is written. The CLI has to be signed in where the script runs. The model is `sonnet`; `CHANGELOG_MODEL`
picks another.

To see a draft without cutting anything:

```sh
cargo xtask --dry-run changelog-entry 9.9.9 --since v0.9.4   # add --promote to condense rc entries
```

Then it runs `cargo xtask lint` (no unit tests, the private-names check, `affected.toml`, and `check-server-compat`) and the
gate (`cargo xtask gate` runs it alone): `cargo fmt --check`, clippy for `hyprlayer-client`, `hyprlayer-ui`
and `hyprlayer-desktop`, one `cargo nextest run` of hyprlayer-e2e's scenarios with the container tier and the
desktop's ssh sign-in (so it needs Docker), a `packaged` build check, and the GPUI E2E scenarios. Every check
and test tier runs to the end whatever the others did (the nextest runs take `--no-fail-fast`), and the gate
then fails naming each one that failed, so one attempt shows every failing test; only a build the tiers need
stops it early. One heavy job runs per host at a time, by an flock on
`~/.cache/hyprlayer-release-gate.lock` (an exclusive handle on the same file under `%USERPROFILE%` on Windows;
`cargo xtask gate --probe` asks whether it is free): the gate and `cargo xtask e2e full` hold it, and a second one
exits at once (code 75) with the holder's pid; re-run it once that job finishes.

On the Mac the gate runs on three hosts at once, each leg logging to `target/gate-<platform>.log`:

- **Linux** (`HL_LINUX_HOST`): xtask checks that host's gate lock is free, copies the tree there with rsync (git's
  tracked and unignored files, pruning the rest but the host's own builds) and runs `cargo xtask gate --here`
  over an ssh connection of its own, with keepalives. That is the whole gate above.
- **Windows** (`HYPRLAYER_WIN_TEST_HOST`, default `HL_WINDOWS_HOST`): xtask refuses unless the host runs neither
  Hyprlayer nor its server (as `smoke-windows --check` does), sends the working tree there as a tarball, and
  `scripts/builders/windows/e2e.ps1` compiles and runs the E2E scenarios that build on Windows (the rest are
  `#![cfg(unix)] // windows: <reason>`) and the GPUI tier natively, under a per-checkout dir in
  `%USERPROFILE%\.cache\hl-run\e2e\` with every home and temp variable inside it, at 4 test threads (`HYPRLAYER_E2E_WINDOWS_THREADS` overrides). It needs cargo-nextest there. Once it holds the
  gate lock, `scripts/builders/windows/prune-e2e.ps1` removes the dirs there whose worktree `git worktree list` no
  longer names, or that no run wrote to for 3 days (`HYPRLAYER_E2E_WINDOWS_MAX_AGE_DAYS`, `0` never), and the
  build output of the others once they sat idle for 12 hours, keeping this
  run's and any a running process names, and prints what each freed. It lists, and leaves, any entry beside `e2e`, `release` and `release-target`; then the leg refuses (exit 76) with under
  40 GB free on that drive (`HYPRLAYER_E2E_WINDOWS_MIN_FREE_GB`). `cargo xtask e2e prune-windows` runs the prune by
  hand under the lock, and `--list` only lists.
- **macOS**: the non-container E2E scenarios and the GPUI tier here, as `E2E_HOST=local cargo xtask e2e full`
  with the gate's profile and filter.

The summary gives each platform's pass, fail or skip, its golden comparison (every platform matches the one golden
set) and its reports in `target/e2e/platforms/<platform>/`; a leg whose reports did not all come back fails. A pass is
recorded only when all three ran and passed, and neither HEAD nor any file but `changelog.json` changed meanwhile.
Interrupting a run, or losing the connection to the Windows host, also stops the Windows leg there, or says it could not.
With a host down, `cargo xtask gate --skip-platform windows --allow-skipped` (or `linux`, `macos`) runs the others
and records a pass that names the platforms that ran (`pass <time> <host> ran=linux,macos skipped=windows`);
without `--allow-skipped` a skipped leg records nothing and the gate fails, and skipping all three is refused. That
pass counts only for a later gate that asks for no more than what ran: a plain `cargo xtask gate` runs again, and a
release, which needs every platform, neither reuses it nor publishes on it. An unreachable host without
`--skip-platform` fails its leg. `GATE_HOST=local` runs only the gate here and, likewise, records only with
`--allow-skipped`, for that same gate alone. A pass on every platform is recorded per commit in `~/.cache/hyprlayer-release/gate/<sha>`, so a re-run or a resume
never runs the gate twice on the same code; the cut's own commit (changelog, version, lock) counts as its
parent's. Only `cargo xtask gate`, run on the machine that releases (the Mac, even when the gate itself runs
on the test hosts), records a pass: `gate --here` and `cargo xtask e2e` record none,
however green. To have the release skip its gate, run `cargo xtask gate` at the commit it cuts from first;
the preflight warns when there is no pass yet, and the release says so when it runs the gate itself. `--ungated` cuts a release candidate without the gate and records it as ungated, which the
preflight refuses for a stable release; promoting an ungated candidate runs the gate first. Nothing else
skips it.

Last, it sets the version in `crates/hyprlayer-desktop/Cargo.toml` and `Cargo.lock`, commits
`release: v<version>` and tags it. Nothing is pushed. If the commit or a tag fails, the cut undoes what it
did, so `release <bump>` simply runs again.

### When main moves

The release commit and its tags go out in one `git push --atomic` after a fresh fetch, so a tag is never
public without its commit on main. If main gained a commit while the release built, the push stops before
anything is public. Then:

```sh
cargo xtask release discard   # drops the unpushed tags and the release commit, keeps the entry in changelog.json
git pull --ff-only
cargo xtask release rc        # cut again on the new main
```

`discard` refuses a tag that is already on origin. A tag that reached origin without its GitHub release
(a run killed between the push and the release) is not a shipped release: `release resume` at that tag
carries on from the push, and `release <bump>` refuses to cut over it. A `server-v` tag counts as
shipped only when its GitHub release holds `hyprlayer-server-sha256sums.txt`; otherwise the next release
ships that server.

## Server releases

The desktop pipeline owns `server-v*`. The server keeps its own version
(ADR-0009) and never takes a release candidate. When `crates/hyprlayer-server`'s version has no tag yet,
the cut tags `server-v<version>` on the release commit. That release, rc or stable, then publishes the
server's GitHub release (never marked latest) with all three binaries and `hyprlayer-server-sha256sums.txt`,
since remote provisioning downloads from it.

The Homebrew formula and `hyprlayer-server-bin` move only on a stable release, and only when the server is
newer than theirs. Their checksums come from the published `hyprlayer-server-sha256sums.txt`, not from the
build at hand, so a stable release whose server first shipped in an rc points at the rc's binaries.

## Publishing

After the cut, the release publishes what it tagged, phase by phase. Each phase is timed, the table prints at
the end, and `target/desktop-release/release-state.json` records the ones done, so `cargo xtask release
resume` (or the same `release` command again) skips them and starts where it stopped. The phases:

1. builds the Linux leg in its container from `git archive HEAD`, and the Windows leg from the same archive,
   compiled natively on the Windows build host over ssh and then signed and packed in its container
   ([RELEASING.md](RELEASING.md#build-containers)). It builds the macOS leg here, Developer ID signed, with the app and the dmg
   each notarized and stapled. `cargo xtask build <linux|windows>` and `cargo xtask build-macos` build one
   leg alone;
2. minisigns the updater tarball and the setup exe with the updater key (base64-encoded minisign
   signature over BLAKE2b-512 into `<file>.sig`), and stops if the key is not the one the apps trust.
   `cargo xtask sign-updater <file>` signs one by hand;
3. writes `updates/latest.json` or `updates/rc.json` and `changelog.json` into a clone of the website, and
   for a stable release whose entry has a `headline`, renders its card ([The website](#the-website));
4. pushes main, the tag and a new `server-v` tag in one atomic push ([When main moves](#when-main-moves));
5. creates the GitHub release (`--prerelease` for an rc), and the server's when it is new;
6. checks every asset URL;
7. pushes the website, then waits for the live manifest to serve the new version;
8. on a stable release, renders the cask and moves the server's formula when its server is newer;
9. pushes the AUR packages: an rc goes to `hyprlayer-desktop-rc-bin`, a stable release to both, plus
   `hyprlayer-server-bin` when its server is newer;
10. on a stable release, posts it to Discord's #announcements ([Announcing](#announcing)).

It needs Docker, the Windows build host reachable over ssh (`HL_WIN_BUILD_HOST`, default
`HL_WINDOWS_HOST`), the AUR ssh key, and the [release configuration](#release-configuration). No Node: the
release, its gate and its lint (`cargo xtask lint`) are Rust and shell.

xtask drives everything outside the containers and the Windows hosts itself: the builder images, the
containers, the ssh and scp to the Windows hosts, the checksums, and the dev install (`cargo xtask
dev-install`). No host-side release or deployment step is a script. The scripts left run where xtask does
not:

| Script | Runs | Why it stays a script |
| --- | --- | --- |
| `scripts/builders/linux/Dockerfile` | `docker build` on the Mac | the Linux builder image |
| `scripts/builders/linux/build-desktop.sh` | the Linux builder container | its desktop entrypoint: compiles, packs the deb, rpm and AUR files |
| `scripts/builders/windows/Dockerfile` | `docker build` on the Mac | the Windows packing image (jsign, NSIS), and `win-clippy`'s cargo-xwin |
| `scripts/builders/windows/package-desktop.sh` | the Windows builder container | its entrypoint: signs and packs the installer, the only step given the signing credentials |
| `scripts/builders/aur/Dockerfile` | `docker build` on the Mac | Arch's makepkg, which renders each `.SRCINFO` |
| `scripts/desktop/compile.sh` | the Linux builder container | the two release `cargo build`s, run by `build-desktop.sh` |
| `scripts/desktop/version.sh` | both builder containers | the version spellings and asset names, which `version.rs` holds on the host |
| `scripts/desktop/render.sh` | both builder containers | fills the packaging templates from `names.env`, as `names.rs` does on the host |
| `scripts/desktop/sign-windows.sh` | the Windows builder container | runs jsign against Azure Artifact Signing |
| `scripts/desktop/windows-signing.sh` | the Windows builder container | whether the build signs, from the six signing variables (`legs.rs` checks the same on the host) |
| `scripts/desktop/smoke-linux-host.sh` | each distro container of `smoke-linux` | installs, checks and launches the packages inside the container |
| `scripts/builders/windows/compile-native.ps1` | the Windows build host, over ssh | the native compile, so gpui's shaders come from `fxc.exe` |
| `scripts/builders/windows/e2e.ps1` | the Windows test host, over ssh | the gate's and `cargo xtask e2e full`'s Windows leg: syncs the tree, holds the host's lock, runs nextest natively |
| `scripts/builders/smoke/windows-host.ps1` | the Windows test host, over ssh | each phase of `smoke-windows`: install, launch, uninstall, restore |
| `scripts/dev-install/windows.ps1` | the Windows machine `dev-install` runs on | the Start-menu shortcut's AUMID and the sweep of running processes, which need COM and CIM |

The Windows ssh connections never share
a ControlMaster, whose keepalives would come from another ssh. Whatever stops a run, a failure or SIGHUP,
SIGINT or SIGTERM, it removes its containers (they carry a `hyprlayer-builder.run` label), kills its build
on the Windows build host, deletes its temporary files, puts back the Windows test host's install, and locks
the release keychain.

Each step leaves a target that is already current alone. A build is reused while
`target/desktop-release/<platform>/.source` matches the version, tree, features and signing (`--rebuild`
ignores it, on resume too). The release notes and the preflight describe the build that is kept, not the
variables of the run that resumes it, so a kept unsigned Windows build is never announced as signed. A
signature is reused while the file and key are the same. A GitHub release only gets the
assets it lacks or holds with other bytes, and its notes body is rewritten when it differs, which replaces
edits made on GitHub. A manifest re-published at the same version keeps its first
`pub_date`. Notarization is resumable too: each submission's id is kept beside the build, keyed by what was
submitted, so a run that stopped while Apple was working waits on the same submission instead of sending
another; a rejected one prints Apple's log. So a release that failed halfway is resumed as is.

The manifest's platforms are `darwin-aarch64` and `windows-x86_64` with their signatures, and
`linux-x86_64-deb` and `linux-x86_64-rpm`, which the app reads for its update notice. The Linux entries
carry an empty `signature` so 0.9.x installs reading `latest.json` accept the manifest.

**Windows signing.** With none of the six variables set, a release candidate builds Windows unsigned and
warns. A stable release stops before building anything, because everyone on Windows would update to a build
SmartScreen cannot name. To ship a stable one unsigned on purpose, run with
`HYPRLAYER_ALLOW_UNSIGNED_WINDOWS=1`; it prints a warning banner. The preflight fails the same way in a dry
run, so the rehearsal shows the refusal. A build kept from an earlier run counts as what it was built as,
whatever the variables say now. Setting some of the six and not the rest always stops.

On macOS, xtask adds Docker Desktop's bin directory to `PATH`, since an ssh session lacks it and Docker then
cannot find its credential helper.

### The website

The website is a separate repo that its host builds on every push. The release only writes the manifest and
the changelog into a clone and pushes them: building the site is the site's own job, so a release needs no
Node. A build that fails there means the new manifest never deploys, which the live check below catches.

After the push it polls the manifest the apps read (`DEFAULT_BASE` in
`crates/hyprlayer-client/src/update/mod.rs`) for five minutes (`HYPRLAYER_DEPLOY_TIMEOUT`, in seconds),
until it serves the pushed file byte for byte, so an older copy of the same version does not pass.
If it never does, it stops with "the website didn't deploy: check its host". Fix the
deployment, then `cargo xtask release resume`: it picks up where it stopped.

**The link-preview card.** Each stable release has a page at `https://hyprlayer.dev/releases/<version>`,
built from the website's `changelog.json`. Its `og:image` is `public/og/releases/<version>.png` when the site
has that file, and the site's default image otherwise. Before the website commit, the publish runs the
website's own `scripts/og/release-card.sh <version> <headline> <accent>` in the clone, so the card ships in
the same push as the page. It needs Chrome or Chromium: `CHROME`, one on PATH, or the macOS app. Without one,
or when the render fails, it warns and the page keeps the default image. A card the website already has is
kept, so a resumed publish commits nothing new.

### Announcing

A stable release ends by posting to the Hyprlayer Discord's #announcements, through a webhook named
"Hyprlayer" with its logo, so the post sets no name or avatar of its own and pings no one:

```
Hyprlayer <version> has been released!

<summary>

https://hyprlayer.dev/releases/<version>
```

It first waits, like the manifest check, until the release's page and its `og:image` both load, so Discord's
preview shows the card. Release candidates are never announced, and `--no-announce` skips it. A version is
posted once: the message id is kept in `${XDG_STATE_HOME:-~/.local/state}/hyprlayer-release/announced/<version>`,
and a later run finds it and posts nothing. A post that fails (no webhook, the page never loading, Discord
refusing it) does not fail the publish: it prints the text to paste by hand and the command that records it.
To post again for a version, or to see the message:

```sh
cargo xtask announce 0.10.0             # waits for the page, posts, records the message id
cargo xtask --dry-run announce 0.10.0   # prints the message and sends nothing
```

The webhook URL is `HYPRLAYER_DISCORD_WEBHOOK_URL`, in `release.env` (mode 600) or the environment. It is a
secret: curl reads it on stdin, so it is never in argv, the log or an error.

### Rehearsing

```sh
cargo xtask --dry-run release rc     # or promote, patch, a version, resume
```

A dry run reads no credentials and changes nothing: the preflight's failures are printed and the plan goes
on, and every phase prints each command it would run (the cut, the gate, the builds, codesign, notarytool,
the GitHub releases, the website and AUR pushes) without running it, and prints the Discord post.

### Smoke tests

`cargo xtask release --smoke …` install-tests what it built before it asks to publish. The Windows test host
is checked before anything builds, and a signed smoke test without `HYPRLAYER_SIGNING_PUBLISHER` stops in
the preflight.

- **Linux** (`cargo xtask smoke-linux <packages-dir>`, Docker only): installs the deb on Ubuntu 24.04 and
  Debian 13, the rpm on Fedora and the rc AUR package on Arch, and checks the `/usr/bin` links, the
  libraries, the server and `install-source`. On Arch it also launches the app under Xvfb with software
  Vulkan until it reaches its server.
- **Windows** (`cargo xtask smoke-windows <setup.exe> <hyprlayer-server.exe>`, on `HYPRLAYER_WIN_TEST_HOST`,
  default `HL_WINDOWS_HOST`; `--check` only checks that the host is reachable and idle): installs, launches,
  checks the toast AUMID and the server connection, uninstalls, and puts back the host's install and
  profile, as [RELEASING.md](RELEASING.md#smoke-tests---smoke) describes. A signed build must also show a
  valid, timestamped signature on the setup exe, the app, the server and the uninstaller, from a
  certificate named `HYPRLAYER_SIGNING_PUBLISHER`.

## Retracting a release

```sh
cargo xtask retract 0.10.1       # latest.json back to the stable before it
cargo xtask retract 0.10.1-rc.2  # rc.json back to the candidate before it
```

Only the release a manifest is serving can be retracted. It needs `HYPRLAYER_WEBSITE_REPO`, gh with access to the website,
and this repo (it reads origin's tags). The version may be written with or without its `v`. It:

1. takes the previous release's manifest from the website's git history, byte for byte, so nothing is built
   or signed again, and checks that its assets are still downloadable. The first release candidate has none
   before it, so `rc.json` is removed;
2. drops the retracted version from the website's `changelog.json`, which the home page banner and 0.9.x
   Linux builds read, and adds it to `updates/retracted.json`. The repo's `changelog.json` is history and
   stays as it is: a release leaves retracted entries out of what it uploads, and refuses to publish a
   retracted version again;
3. asks, pushes, and waits for the live manifest. `--yes` skips the question. The site's host builds it;
   the live check catches a failed deployment.

**Retract the candidate too.** A promoted release is its last candidate's code, and the Dev channel still
reads `rc.json`. When that still offers a candidate of the stable version you retract, it says so and
prints the command. It leaves the decision to you.

It goes back one good release and no further: the manifest's history and the release tags on origin must name
the same previous release. If they differ because a tagged release never reached the manifest (a publish that
stopped halfway), or must not come back, pass `--skip <version>`. A run whose push succeeded and whose
deployment did not is re-run as is.

**Nobody is downgraded.** Every app installs only a version above its own: the GPUI client
(`hyprlayer-client`'s `update/offer.rs`) and 0.9.x installs on macOS, Windows, and Linux. An app already on the retracted release sees the lower manifest and reports it is up
to date. A removed `rc.json` reads as no candidate. An app that had already found the retracted release can
still install it until it checks again. So retracting stops the spread; **to fix those who have it, publish a
higher version.** Cut it from the fix, and do not `promote` a retracted candidate.

The retract only moves the website. For the rest:

- **GitHub:** `gh release edit v<retracted> --prerelease --latest=false`, and for a stable release
  `gh release edit v<previous> --latest`, since the website's download link is the latest release.
- **AUR and Homebrew:** revert the retracted release's commit in the package's AUR repo, and for a stable
  release the cask's commit in the tap, then push. New installs get the previous release; installed ones are
  not downgraded.

Rehearse against a full clone of the website (not `--depth 1`), with nothing pushed:

```sh
cargo xtask --dry-run retract <version> --fixtures <dir>   # <dir>/site is the clone
```

`<dir>/tags.txt`, one tag per line, replaces this repo's tags.

## Release configuration

Every signing or personal value comes from the environment: nothing has a default in the repo, and the
preflight names each variable a run lacks. On the release Mac they live in one place, the config dir
(`~/.config/hyprlayer-release`, or `HYPRLAYER_RELEASE_CONFIG`), mode 700, each file in it mode 600; a run
refuses a secret file others can read. A CI runner sets the same variables from its secrets instead.

| File | Holds |
| --- | --- |
| `release.env` | `KEY=value` lines for the variables below; the environment wins over it |
| `gh-token` | the GitHub token the release pushes with (GH_TOKEN); git gets it through `gh auth git-credential`, never osxkeychain |
| `keychain-password` | the release keychain's password, random |
| `AuthKey_<APPLE_API_KEY>.p8` | the App Store Connect API key |
| `hyprlayer_updater.key` | the updater's minisign private key (override with `HYPRLAYER_UPDATER_KEY_PATH` or `HYPRLAYER_UPDATER_KEY`) |

| Variable | Needed for | What |
| --- | --- | --- |
| `APPLE_SIGNING_IDENTITY` | a release on macOS | the Developer ID Application identity's full name |
| `APPLE_API_KEY` | a release on macOS | the App Store Connect API key id; the key file is named after it |
| `APPLE_API_ISSUER` | a release on macOS | the App Store Connect issuer id |
| `HYPRLAYER_WEBSITE_REPO` | a release, a retract | `owner/name` of the website repo that serves `updates/*.json` |
| `GH_TOKEN` | a release, a retract | a token that can push to the releases, website and tap repos (`gh-token` sets it) |
| `HYPRLAYER_AUR_MAINTAINER` | optional | the AUR packages' `# Maintainer:` line, as `Name <address>` |
| `HYPRLAYER_RELEASE_AUTHOR_NAME`, `HYPRLAYER_RELEASE_AUTHOR_EMAIL` | optional | the website, tap and AUR commits' author; git's own without them |
| `HYPRLAYER_DISCORD_WEBHOOK_URL` | optional | the #announcements webhook a stable release posts to; without it the publish prints the post |
| `HYPRLAYER_UPDATER_KEY_PATH` or `HYPRLAYER_UPDATER_KEY` | optional | the updater key, as a file or its text; `<config dir>/hyprlayer_updater.key` by default |
| `HYPRLAYER_UPDATER_KEY_PASSWORD` | optional | password for an encrypted updater key |
| the six `AZURE_*` / `HYPRLAYER_SIGNING_*` | a stable release | Authenticode for Windows ([setup](RELEASING.md#windows-authenticode-through-azure-artifact-signing)) |
| `HYPRLAYER_RELEASE_CONFIG`, `HYPRLAYER_RELEASE_KEYCHAIN` | optional | the config dir and the release keychain, moved |
| `HYPRLAYER_NOTARY_TIMEOUT` | optional | how long one run waits on Apple's notary (default 2h) |

### Headless signing

The login keychain is locked in an ssh session, so codesign there fails with `errSecInternalComponent`.
The release signs from a keychain of its own instead, `~/Library/Keychains/hyprlayer-release.keychain-db`
(`HYPRLAYER_RELEASE_KEYCHAIN`), holding only the Developer ID Application identity. Its key's partition list
lets codesign use it without a prompt. A run unlocks it with its password (it locks again after 6 hours idle)
and signs with `codesign --keychain … --timestamp --options runtime`. It never puts the keychain on the
search list, since `--keychain` finds it there; the password goes to `security -i` on stdin, never in argv,
where `ps` would show it. The keychain is locked again when the run ends, fails or is stopped (SIGINT,
SIGTERM, SIGHUP), and the preflight leaves it as locked as it found it. A search-list entry an older run
left behind is taken off by the next run or preflight, with a warning. Notarization uses the
App Store Connect API key (`notarytool --key --key-id --issuer`), never an Apple ID or the login keychain.

Set it up once, on the Mac, at its desk:

1. Export the Developer ID Application identity from Keychain Access (My Certificates, the identity, File →
   Export Items) as a `.p12` with a password. With exactly one identity in the login keychain you can skip
   this: step 2 exports it read-only, and macOS asks once to allow that.
2. Run, with the `.p12`'s password in `HYPRLAYER_P12_PASSWORD` or typed when asked:

   ```sh
   cargo xtask setup-mac-signing --p12 <file>.p12 --notary-key /path/to/AuthKey_<id>.p8 \
     --issuer <issuer id> --website-repo <owner/name> --gh-account <publishing account>
   ```

   It makes the config dir and the release keychain, imports the identity, sets the partition list, adds
   Apple's Developer ID G2 intermediate when no keychain has it, copies the notary key, writes `release.env`
   and `gh-token`, and signs a test binary to prove it works. It never changes or deletes the login keychain
   or a certificate in it, and running it again changes nothing already in place (`--recreate` remakes the
   release keychain alone). It refuses a keychain path that is the login or default keychain, one already
   on the search list, or one outside your home, so `--recreate` can delete only its own.
   `cargo xtask setup-mac-signing --help` lists each step; `--dry-run` prints them on a Mac never set up.
3. Delete the `.p12`.
4. From an ssh session, run `cargo xtask preflight rc`: the signing, notary and gh lines should pass.


## Upgrading from 0.9.x installs

What each existing 0.9.x install does at the first 0.10.0 stable:

| Install | What happens |
| --- | --- |
| macOS | The updater reads `latest.json`, unpacks the tarball over `Hyprlayer.app` and relaunches `Contents/MacOS/Hyprlayer`. Same bundle id and team, so permissions carry over. |
| Windows | The updater runs the setup exe with `/P /R /UPDATE /ARGS …`. The installer waits for `Hyprlayer.exe` to exit, installs over the existing dir and uninstall key, and relaunches. |
| deb, rpm | Package `hyprlayer` upgrades in place: `/usr/bin/hyprlayer-server` and the old desktop file go, `/usr/bin/Hyprlayer` stays as a link. |
| AUR | `paru -Syu` takes the new `hyprlayer-desktop-bin`, which no longer conflicts with `hyprlayer-server`. |
| Homebrew | The cask keeps `app "Hyprlayer.app"`, with `auto_updates true`. |

Settings, projects, hosts and the running server carry over, since both use the same per-identifier
dirs. Previous client-local UI state (theme, zoom, dismissed tours) does not, and the release notes
should say so.

The first stable publish rewrites the cask from the template and cleans `hyprlayer-desktop-bin`'s AUR
repo of the old unit file. The first rc publish creates `hyprlayer-desktop-rc-bin` on the AUR.
