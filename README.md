<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/banner-dark.webp" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/banner-light.webp" />
    <img src="docs/assets/banner-light.webp" width="1012" alt="Hyprlayer. A multi-agent orchestrator for Claude Code, Codex, and Antigravity. Build features at scale." />
  </picture>
</p>

<h1 align="center">Hyprlayer</h1>

<p align="center">
  <a href="https://hyprlayer.dev">Website</a> ·
  <a href="#install">Install</a> ·
  <a href="https://hyprlayer.dev/cli/getting-started/installation">Docs</a> ·
  <a href="https://github.com/BrightBlock/hyprlayer-app/releases">Changelog</a> ·
  <a href="https://discord.gg/QFyX2FVkZM">Discord</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/lead-engineer-dark.webp" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/lead-engineer-light.webp" />
    <img src="docs/assets/lead-engineer-light.webp" width="1012" alt="The Lead Engineer in Hyprlayer summing up seven pull requests built by Claude Code, Codex, Antigravity, and OpenCode agents, with the new tests in each" />
  </picture>
</p>

Hyprlayer Desktop is powered by a Lead Engineer. Describe the feature you want, and it spins up the
workstreams, orchestrates the agents, and manages shipping, so you don't have to be the glue or the
plumber hooking it all together.

## The Lead Engineer

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/control-room-dark.webp" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/control-room-light.webp" />
    <img src="docs/assets/control-room-light.webp" width="1012" alt="The view from a control room over a station hall: trains at their platforms, each with a blue line along its side. One is pulling out, with a burst of blue light behind it." />
  </picture>
</p>

You describe a feature to the Lead like you would to another engineer. It splits the work into
workstreams, starts Claude Code, Codex, Antigravity, or OpenCode on each one, and checks what they
did. When the work passes, it opens the PRs and puts them in the merge queue in order. You give the
OK to merge.

You set the rules for how you develop, test, and ship, and the Lead passes them to every agent it
starts. It asks you before a force-push or a deploy.

## Merge queue

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/train-dark.webp" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/train-light.webp" />
    <img src="docs/assets/train-light.webp" width="1012" alt="The whole train from the side in the station hall: the engine and three cars coupled behind it, with one blue line running through all four. Markers above it number them 01 to 04: stacked PRs in merge order." />
  </picture>
</p>

Big features are hard to review in one PR. The Lead breaks them into smaller stacked PRs that are
easier to verify, and the merge queue merges them in the right order. You could wire that up with a
few agents yourself, but it's a pain. This works out of the box.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/merge-queue-dark.webp" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/merge-queue-light.webp" />
    <img src="docs/assets/merge-queue-light.webp" width="658" alt="The merge queue: four pull requests merged, two waiting on one click, one next in line" />
  </picture>
</p>

## Built-in MCP server

Hyprlayer has an MCP server built in, and that's how the Lead controls the app. Other agents can use
it too. A Claude Code agent can hand a piece of work to Codex and check on it. You choose how much
they can do: Off, Read, or Full.

## Knowledge graph

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/knowledge-graph-dark.webp" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/knowledge-graph-light.webp" />
    <img src="docs/assets/knowledge-graph-light.webp" width="1012" alt="The knowledge graph: research, plans, PRs, and handoffs drawn as points joined by blue lines" />
  </picture>
</p>

Research, plans, PRs, and handoffs link to each other, and together they make up a graph. Any agent
or teammate can read it, so Codex can pick up what Claude Code learned.

They live in git by default, or in Obsidian. You can also keep them in Notion or Anytype, but those
don't show up in the graph.

## Install

It's free and uses the Claude Code, Codex, Antigravity, and OpenCode logins you already have.
Every build is on the
[latest release](https://github.com/BrightBlock/hyprlayer-app/releases/latest).

### macOS (Apple Silicon)

```sh
brew install --cask brightblock/tap/hyprlayer-desktop
```

Or download the `.dmg` from the latest release.

### Windows (x64)

Download the `-setup.exe` installer from the latest release and run it. It
isn't code-signed yet, so SmartScreen warns: choose **More info → Run anyway**.

### Arch Linux (x86_64)

```sh
yay -S hyprlayer-desktop-bin    # or: paru -S hyprlayer-desktop-bin
```

### Debian and Ubuntu (x86_64)

Download `hyprlayer-desktop_<version>_amd64.deb` from the latest release, then:

```sh
sudo apt install ./hyprlayer-desktop_<version>_amd64.deb
```

Use `apt` rather than `dpkg -i` so the dependencies resolve.

### Fedora, RHEL, and openSUSE (x86_64)

Download `hyprlayer-desktop-<version>.x86_64.rpm` from the latest release, then:

```sh
sudo dnf install ./hyprlayer-desktop-<version>.x86_64.rpm                           # Fedora, RHEL
sudo zypper install --allow-unsigned-rpm ./hyprlayer-desktop-<version>.x86_64.rpm   # openSUSE
```

The Linux packages need Vulkan and glibc 2.36 or newer: Debian 12, Ubuntu 24.04,
Fedora 40, RHEL 10, openSUSE Leap 16.0, or later. openSUSE Tumbleweed and Arch
work too. The RPM isn't signed, so zypper needs `--allow-unsigned-rpm`.

### The CLI

The app needs the [hyprlayer CLI](https://hyprlayer.dev/cli/getting-started/installation)
and installs it for you during setup. It also gives you the same workflow's slash
commands in your terminal. To install it yourself:

```sh
brew install brightblock/tap/hyprlayer   # macOS
winget install BrightBlock.Hyprlayer     # Windows
yay -S hyprlayer-bin                     # Arch
```
