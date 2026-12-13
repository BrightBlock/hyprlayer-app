# Releasing Hyprlayer

Desktop releases are cut, gated, built, signed, notarized, and published by
`cargo xtask release`. See **[RELEASING-desktop.md](RELEASING-desktop.md)** for
the full release workflow, versioning, channels, retraction, and macOS release
configuration.

This document is the platform-infrastructure reference that
`RELEASING-desktop.md` links to: Azure Artifact Signing on Windows, the Docker
build containers and Windows native build host, smoke tests, and Linux
packaging/updates.

Releases are published on the public source repo, `BrightBlock/hyprlayer-app`,
so the updater can download their assets without authenticating. Releases up to
v0.9.0 also live on `BrightBlock/hyprlayer-releases`, which installed builds
before that version still use to provision remote servers.

## Code signing

**macOS builds are Developer ID–signed and notarized** by `cargo xtask` (using
the release keychain set up with `cargo xtask setup-mac-signing`; see
[RELEASING-desktop.md](RELEASING-desktop.md#headless-signing)), so first-launch
users get no Gatekeeper warning. **Windows is signed with Azure Artifact Signing**
(below), or SmartScreen shows an "unknown publisher" prompt (*More info → Run
anyway*). The in-app updater is independent of OS code signing: it verifies the
separate ed25519/minisign signature baked into `crates/hyprlayer-client/src/update/mod.rs`
(`TAURI_SIGNING_PRIVATE_KEY*`, shared with 0.9.x Tauri installs so they update
smoothly to GPUI), regardless of OS code-signing status.

### macOS (Developer ID + notarization)

One-time setup on the build Mac:

1. **Developer ID Application certificate** — create it in the
   [Apple Developer portal](https://developer.apple.com/account/resources/certificates/list)
   (certificate type **Developer ID Application** — *not* "Apple Distribution",
   which is App-Store-only). Generate the CSR from Keychain Access so the private
   key stays local, then double-click the downloaded `.cer` to install it into
   your **login** keychain. Confirm with `security find-identity -v -p codesigning`.
2. **App Store Connect API key** for notarization — generate a Team Key under
   [App Store Connect → Integrations](https://appstoreconnect.apple.com/access/integrations/api),
   download the one-time `.p8`, and pass it to `cargo xtask setup-mac-signing`
   (see [RELEASING-desktop.md](RELEASING-desktop.md#headless-signing)).

Verify a cut build with `spctl -a -vvv -t install <app>` and
`xcrun stapler validate <dmg>`.

> **Back up** both the Developer ID `.p12` (export from Keychain Access) and the
> notary `.p8` — the `.p8` can only be downloaded once.

### Windows (Authenticode through Azure Artifact Signing)

Desktop releases (`cargo xtask release`, see
[RELEASING-desktop.md](RELEASING-desktop.md)) sign the Windows build with Azure
Artifact Signing, which Microsoft called Trusted Signing before. Microsoft holds
the key and issues certificates that last three days, so there is no `.pfx` or USB
token.

**One-time Azure setup.** Identity validation takes 1 to 30 business days, so start
early. The portal steps are Microsoft's
[quickstart](https://learn.microsoft.com/en-us/azure/artifact-signing/quickstart).

1. Use a paid Azure subscription (free, trial and sponsored ones are refused).
   Under *Subscriptions → Resource providers*, register `Microsoft.CodeSigning`.
2. Create an **Artifact Signing account** (Basic SKU, about $10 a month, billed from
   creation). Note its region's endpoint, for example
   `eus.codesigning.azure.net` for East US.
3. On the account, give yourself the **Artifact Signing Identity Verifier** role.
4. Under the account's *Identity validation*, request a **Public** validation for
   BrightBlock and complete it. It asks for a business identifier, a website, two
   addresses on the company domain and the representative's own ID. Public Trust is
   open to organizations in the US, Canada, the EU, the UK and a few other
   countries.
5. Create a **certificate profile** of type **Public Trust** from that validation
   (not *Public Trust Test*, which Windows does not trust).
6. In *Microsoft Entra ID → App registrations*, register an app (for example
   `hyprlayer-release-signing`), then *Certificates & secrets → New client secret*.
   The value is shown once. Note the **tenant ID** and **client ID** too, and when
   the secret expires.
7. On the certificate profile, give that app the **Artifact Signing Certificate
   Profile Signer** role.

**On the release Mac.** Store the client secret in the keychain (it prompts for the
value):

```sh
security add-generic-password -a "$USER" -s hyprlayer-windows-signing -w
```

Then export the six variables in the shell that publishes. The secret stays out of
the repo, the builder image and every command line:

```sh
export AZURE_TENANT_ID=<tenant id>
export AZURE_CLIENT_ID=<client id>
export AZURE_CLIENT_SECRET="$(security find-generic-password -s hyprlayer-windows-signing -w)"
export HYPRLAYER_SIGNING_ENDPOINT=<region>.codesigning.azure.net
export HYPRLAYER_SIGNING_ACCOUNT=<account name>
export HYPRLAYER_SIGNING_PROFILE=<certificate profile name>
# For --smoke: the validated organization name, exactly as the certificate's CN shows it.
export HYPRLAYER_SIGNING_PUBLISHER=<publisher name>
```

With none of the first six set, a release candidate builds Windows unsigned and says so, and a stable
release is refused unless `HYPRLAYER_ALLOW_UNSIGNED_WINDOWS=1`. With only some set it stops before
building.

**What gets signed** (`scripts/builders/windows/package-desktop.sh`, with `jsign` in
a builder container of its own, the only one that gets these variables): `Hyprlayer.exe` and `hyprlayer-server.exe` first, then the
uninstaller as `makensis` writes it, then the setup exe. The release's standalone
Windows server is the same signed file. The updater's ed25519 signature is made
afterwards, over the signed setup exe. Every signature carries an RFC 3161
timestamp, so it outlives its certificate.

**Test it before a release** with `cargo xtask build windows` and the
variables set: it builds and signs the Windows leg alone and publishes nothing. On a Windows machine,
`Get-AuthenticodeSignature <setup.exe>` should report `Valid`.

Signing does not clear SmartScreen at once. Microsoft builds reputation from
downloads, which can take several weeks.

### Linux (no OS signing)

Distro packages carry no OS-level code signature of ours. The `.deb` and `.rpm`
go up unsigned; the AUR package's integrity is the `sha256sum` the PKGBUILD pins
against the published `.deb`. There is no ed25519 signature either, because
nothing on Linux self-installs — see below.

## Build containers

`cargo xtask build <linux|windows>` (and `scripts/builders/run.sh <windows|linux> <source.tgz> <out-dir>`)
uses Docker containers on the Mac for Linux cross-compilation and Windows signing/packaging.
Neither container holds a Git credential or the updater signing key.

| Leg | Image (`scripts/builders/`) | Produces |
| --- | --- | --- |
| Windows | `windows/`: `rust:<version>-slim-trixie` with `jsign`, Debian's NSIS, cargo-xwin (for `win-clippy`), LLVM and Zig 0.16.0 | `hyprlayer-desktop_<v>_x64-setup.exe`, `hyprlayer-server-x86_64-pc-windows-msvc.exe` |
| Linux | `linux/`: `rust:<version>-slim-bookworm` with an amd64 bookworm sysroot, `nfpm`, and Zig 0.16.0 | the `.deb`, the `.rpm`, `hyprlayer-server-x86_64-unknown-linux-gnu`, `aur/` and `aur-server/` |

`rust-toolchain.toml` pins Rust, so rustup fetches that toolchain on a host's first build
and `xtask`/`run.sh` passes that version as `RUST_VERSION`, so all three legs compile with
the same toolchain. Bump `rust-toolchain.toml` and the Dockerfiles' default `RUST_VERSION`
when a new stable ships. Zig, which builds `crates/ghostty-vt`, is pinned twice: `mise.toml`
for local builds, and each Dockerfile by version and checksum, so bump them together. Each
leg keeps named volumes for its cargo target dir, registry and `~/.cache`, so a release
after the first rebuilds only the workspace crates. After changing a Dockerfile's pinned
versions, rebuild it with `docker build --no-cache` so its downloads run again.

`run.sh linux <source.tgz> <out-dir> --server-only` runs the image's second
entrypoint, which builds only `hyprlayer-server` against the same volumes. Because
trees other than a release tag then build into `/target`, both entrypoints hold a
lock on it for the whole run and extract with `tar --touch`: cargo judges workspace
crates by source mtime, and a tarball's commit-time mtimes could otherwise pass
another tree's build off as current. `scripts/stage-server-binary.sh` uses it for
the Linux dev server, so a stage starts from the release's compiled dependencies.

**Windows compile runs natively on Windows.** gpui compiles its HLSL shaders with
`fxc.exe`, which exists only on Windows, so `cargo xtask build windows` (and `scripts/builders/run.sh windows`,
through `scripts/builders/windows/compile-native.sh`) does not compile in
the container. It copies the source tarball to the Windows build host over ssh, runs `compile-native.ps1` there (the release build
`scripts/desktop/compile.sh` describes, with the same features, `--locked`, the static CRT and mise.toml's
Zig), and copies `hyprlayer-native.exe` and `hyprlayer-server.exe` back into the stage dir, checking each
one's SHA-256. The script fails unless gpui's build dir holds fxc's output, so the shipped shaders always
come from fxc. Signing (`jsign`) and `makensis` stay in the container, because Debian's `makensis` works
there (`makensis` crashes on macOS arm64) and signing credentials never reach the Windows host. If the host
can't be reached over ssh, the leg fails and says so. It never falls back to a cross-compile. If the Mac side
stops partway, it kills its build on the host.

The build host is `HL_WIN_BUILD_HOST`, or `HL_WINDOWS_HOST` (the Windows test host below) when that
is unset. Each run works in its own `%USERPROFILE%\.cache\hl-run\release\<run id>`, removed when the run
ends, and all runs keep one cargo target dir warm in `%USERPROFILE%\.cache\hl-run\release-target`. On a 2-CPU VM a cold compile takes about 30 minutes, and a
warm one about 20: the tarball's fresh mtimes rebuild the workspace crates. A lock on the target dir
keeps two builds from overlapping. Besides the test host's setup below, the host needs:

- **Visual Studio 2022 or its Build Tools** with the *Desktop development with C++* workload, which
  brings the MSVC linker and the Windows SDK, and the SDK brings `fxc.exe`.
- **rustup** with the MSVC host toolchain. The build runs `rustup toolchain install` in the source tree,
  so rustup installs the toolchain `rust-toolchain.toml` pins the first time it sees it. That is Rust
  1.100.1; gpui-pre 0.3.16 needs 1.100 or later. Nothing on the host needs changing when the pin moves.
- **mise** (`winget install jdx.mise`) and mise.toml's Zig: `mise install zig@0.16.0`. The build seeds
  Zig's package cache from `vendor/zig-pkg`, so it fetches nothing. `ZIG` overrides the binary.
- About 15 GB free on `C:` for the target dir.

**Linux.** `mmdebstrap --variant=extract` unpacks the sysroot without running
anything. Debian's `makepkg` fails on these PKGBUILDs, so `run.sh` renders each
`.SRCINFO` with Arch's, in a two-second amd64 step (`scripts/builders/aur/`).

### Smoke tests (`--smoke`)

`cargo xtask release --smoke` install-tests what it built before publishing
(see [RELEASING-desktop.md](RELEASING-desktop.md#smoke-tests)). Any failure,
including a Windows test host that is unreachable or busy, stops the release with
nothing published; the rerun reuses every built artifact.

- **Linux** (`cargo xtask smoke-linux <packages-dir>`) needs only Docker. It installs the
  deb on Ubuntu 24.04 and Debian 13, the rpm on Fedora (`fedora:latest`, which
  floats) and the AUR package on Arch through `makepkg -si`, then launches the
  Arch install under Xvfb with software Vulkan and checks that it reaches its server.
- **Windows** (`cargo xtask smoke-windows`, driving `scripts/builders/smoke/windows-host.ps1`)
  installs, launches, closes and uninstalls the build on a real Windows host over SSH
  (`HYPRLAYER_WIN_TEST_HOST`, default `HL_WINDOWS_HOST`), then puts back whatever install
  was there. It refuses to start while Hyprlayer or its server runs on the host, because
  installing closes the app and uninstalling kills the server along with any agents it hosts.
  For the run it moves the host's Hyprlayer profile
  (`%APPDATA%\ai.brightblock.hyprlayer` and `%LOCALAPPDATA%\ai.brightblock.hyprlayer`)
  into `%LOCALAPPDATA%\hl-smoke-backup`, so the build under test starts fresh and
  never opens the real database, settings or `hosts.json`; the CLI's shared config
  and skill stores under `%APPDATA%\hyprlayer` stay where they are. If the restore
  fails, the script says where the profile is and how to move it back. The app's
  quit confirmation keeps it open after WM_CLOSE, so the test stops it before
  uninstalling.

**The Windows test host.** Any Windows machine reachable over `ssh` as
`HL_WINDOWS_HOST` (`scripts/hosts.env.example`). It is also where the GPUI desktop's
Windows release compiles (see "Build containers"). Nothing in the release scripts
starts or stops it. If the agent offers many keys, its `ssh` config entry needs
`IdentitiesOnly yes`, or sshd's `MaxAuthTries 6` refuses the login.

On the host:

- **OpenSSH Server**: `Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0`,
  then `Set-Service sshd -StartupType Automatic; Start-Service sshd`.
- **The public key goes in `C:\ProgramData\ssh\administrators_authorized_keys`**,
  not `~/.ssh/authorized_keys`, because the account is an Administrator. Its ACL
  must grant only `Administrators` and `SYSTEM`
  (`icacls <file> /inheritance:r /grant Administrators:F /grant SYSTEM:F`).
  A wrong ACL is a silent auth failure, not an error.
- **Leave sshd's `DefaultShell` alone — it must stay `cmd.exe`.** The smoke test
  addresses its working dir as `%LOCALAPPDATA%\Temp\hl-smoke`, and that variable
  only expands under `cmd`.

### Linux packaging

The Linux leg cross-compiles against a Debian **bookworm** sysroot, so the ELF
needs glibc 2.34 at most, and packages `.deb`, `.rpm`, and AUR files from
`packaging/desktop/linux/` (`nfpm.yaml`, `PKGBUILD.in`, `PKGBUILD-rc.in`). The
packages install on Ubuntu 24.04, Debian 13, Fedora and Arch (checked by
`cargo xtask smoke-linux`), and the standalone server also starts on Ubuntu
22.04, Debian 12 and RHEL 9 remote hosts.

The AUR package is `hyprlayer-desktop-bin` (`hyprlayer-desktop-rc-bin` for RCs)
— a **binary** package whose `package()` unpacks the published `.deb`, which is
transport only, with no Debian runtime involved.

### How Linux updates work

Every Linux install comes from a distro package that pacman/apt/dnf owns, so
nothing writes over `/usr/bin` in-app. The manifests carry `linux-x86_64-deb`
and `linux-x86_64-rpm` URLs (with an empty `signature` for compatibility with
0.9.x Tauri installs still reading `latest.json`). When a manifest the app's
channel reads names a newer version with those keys, the update notice shows the
package-manager commands for that install.

### Update channels

Settings → General → Updates offers Stable and Dev. The choice is saved in
`native-release-channel.json`. Stable reads `latest.json`. Dev reads
`latest.json` and `rc.json` and takes the greater version, so it follows a
stable release that passes the last rc. Neither ever installs an older version.

### Testing against a staging server

A packaged release build reads `HYPRLAYER_UPDATE_BASE`: a folder holding
`latest.json`, `rc.json` and `changelog.json`, over https, or over http on this
machine only. Downloads are still checked against the built-in minisign key.
