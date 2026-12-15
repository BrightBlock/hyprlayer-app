//! The GPUI desktop's Linux and Windows builds in the builder containers (scripts/builders/<platform>/): Linux
//! compiles and packs in its container, Windows compiles natively on the Windows build host and is signed and
//! packed in its container. The scripts inside the images stay; this drives them. Containers run on the Docker
//! host's own architecture (on the Mac, arm64 cross-compiling), so neither needs Rosetta or QEMU;
//! HYPRLAYER_BUILDER_PLATFORM overrides it.

use crate::cleanup::on_exit;
use crate::cmd::{Cmd, dry_run};
use crate::config::env;
use crate::legs::{WindowsSigning, windows_signing};
use crate::ui;
use crate::windows;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq)]
pub enum Platform {
    Linux,
    Windows,
}

impl Platform {
    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "linux" => Ok(Self::Linux),
            "windows" => Ok(Self::Windows),
            _ => bail!("no builder for {name}: linux or windows"),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Windows => "windows",
        }
    }
}

fn docker_platform() -> Result<String> {
    if let Some(p) = env("HYPRLAYER_BUILDER_PLATFORM") {
        return Ok(p);
    }
    let arch = Cmd::new("docker")
        .args(["info", "--format", "{{.Architecture}}"])
        .timeout(30)
        .read()
        .context("Docker is not running")?;
    Ok(match arch.as_str() {
        "aarch64" | "arm64" => "linux/arm64",
        _ => "linux/amd64",
    }
    .into())
}

/// A temporary dir, removed when this drops or a signal stops the run.
pub struct TempDir(pub PathBuf, #[expect(dead_code)] crate::cleanup::OnExit);

impl TempDir {
    pub fn new(what: &str) -> Result<Self> {
        let dir =
            std::env::temp_dir().join(format!("hyprlayer-builder-{what}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let removes = {
            let dir = dir.clone();
            on_exit(format!("{} is removed", dir.display()), move || {
                let _ = std::fs::remove_dir_all(&dir);
            })
        };
        Ok(Self(dir, removes))
    }
}

fn volume(host: &Path, at: &str) -> String {
    format!("{}:{at}", host.display())
}

/// Builds `platform`'s desktop packages with `features` from `tarball` (a `git archive`) into `out`.
/// CARGO_BUILD_JOBS passes through; unset, it passes nothing, so each builder keeps its default.
pub fn desktop(
    root: &Path,
    platform: Platform,
    features: &str,
    tarball: &Path,
    out: &Path,
) -> Result<()> {
    if platform == Platform::Windows {
        // A half-configured signing setup fails here rather than after the compile.
        if let WindowsSigning::Half(missing) = windows_signing() {
            bail!(
                "Windows signing is half configured: set {} too, or unset the others (docs/RELEASING.md)",
                missing.join(" ")
            );
        }
    }
    let run = Run::prepare(root, platform)?;
    let (image, docker, label) = (&run.image, &run.docker, &run.label);
    let input = TempDir::new("in")?;
    let out = match dry_run() {
        true => std::path::absolute(out)?,
        false => {
            std::fs::copy(tarball, input.0.join("hyprlayer-src.tgz"))
                .with_context(|| format!("no source tarball at {}", tarball.display()))?;
            std::fs::create_dir_all(out)?;
            std::fs::canonicalize(out)?
        }
    };
    // The entrypoint's bash ignores signals as PID 1, so --init with TINI_KILL_PROCESS_GROUP signals its whole group.
    let container = || {
        Cmd::new("docker")
            .args([
                "run",
                "--rm",
                "--init",
                "--env",
                "TINI_KILL_PROCESS_GROUP=1",
            ])
            .args(["--label", label, "--platform", docker])
    };
    match platform {
        // Named volumes, not bind mounts: a cargo target dir on a macOS file share is slow, and these stay warm
        // across releases.
        Platform::Linux => {
            let cache = |what: &str, at: &str| format!("hyprlayer-builder-linux-{what}:{at}");
            container()
                .args([
                    "--env",
                    "HYPRLAYER_DESKTOP_FEATURES",
                    "--env",
                    "CARGO_BUILD_JOBS",
                ])
                .env("HYPRLAYER_DESKTOP_FEATURES", features)
                .args(["--volume", &volume(&input.0, "/in:ro")])
                .args(["--volume", &volume(&out, "/out")])
                .args(["--volume", &cache("target", "/target")])
                .args(["--volume", &cache("cargo", "/usr/local/cargo/registry")])
                .args(["--volume", &cache("cache", "/root/.cache")])
                .args([
                    "--entrypoint",
                    "bash",
                    image,
                    "/usr/local/bin/hyprlayer-build-desktop",
                ])
                .run()?;
            srcinfo(root, label, &out)
        }
        // Compiled natively on the build host, so gpui's shaders come from fxc.exe. Only the packing container
        // gets the signing credentials, by name, so they stay out of every argument list and image, and out of
        // reach of the compile's build scripts. It mounts none of the compile's volumes.
        Platform::Windows => {
            let stage = TempDir::new("stage")?;
            windows::compile(root, features, &input.0.join("hyprlayer-src.tgz"), &stage.0)?;
            crate::legs::WINDOWS_SIGNING_VARS
                .iter()
                .fold(container(), |cmd, var| cmd.args(["--env", var]))
                .args(["--volume", &volume(&input.0, "/in:ro")])
                .args(["--volume", &volume(&stage.0, "/stage:ro")])
                .args(["--volume", &volume(&out, "/out")])
                .args([
                    "--entrypoint",
                    "bash",
                    image,
                    "/usr/local/bin/hyprlayer-package-desktop",
                ])
                .run()
        }
    }
}

/// A builder image made for this run, and the label its containers carry so a stop removes only this run's.
struct Run {
    image: String,
    docker: String,
    label: String,
    _containers: crate::cleanup::OnExit,
}

impl Run {
    /// Builds `platform`'s image with the host's rustc, so every leg compiles with the same toolchain.
    fn prepare(root: &Path, platform: Platform) -> Result<Self> {
        let rust = Cmd::new("rustc").arg("-V").read()?;
        let rust = rust
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_string();
        let docker = docker_platform()?;
        let image = format!("hyprlayer-builder/{}", platform.name());
        ui::say(format!("preparing {image} (rust {rust}, {docker})"));
        Cmd::new("docker")
            .args(["build", "--quiet", "--platform", &docker])
            .args(["--build-arg", &format!("RUST_VERSION={rust}")])
            .args(["--tag", &image])
            .arg(root.join("scripts/builders").join(platform.name()))
            .run_quiet()?;
        let label = format!(
            "hyprlayer-builder.run={}",
            env("HYPRLAYER_BUILDER_RUN").unwrap_or_else(|| format!("xtask-{}", std::process::id()))
        );
        let _containers = {
            let label = label.clone();
            on_exit("this run's build containers are removed", move || {
                remove_containers(&label)
            })
        };
        Ok(Self {
            image,
            docker,
            label,
            _containers,
        })
    }
}

/// Builds the Linux hyprlayer-server alone from `tarball` into `out/hyprlayer-server-<triple>`, in the Linux
/// builder with the release leg's warm volumes and glibc floor, and returns the version it built.
pub fn linux_server(root: &Path, tarball: &Path, out: &Path) -> Result<String> {
    let run = Run::prepare(root, Platform::Linux)?;
    let input = TempDir::new("in")?;
    std::fs::copy(tarball, input.0.join("hyprlayer-src.tgz"))
        .with_context(|| format!("no source tarball at {}", tarball.display()))?;
    std::fs::create_dir_all(out)?;
    let out = std::fs::canonicalize(out)?;
    let cache = |what: &str, at: &str| format!("hyprlayer-builder-linux-{what}:{at}");
    let (built, log) = Cmd::new("docker")
        .args([
            "run",
            "--rm",
            "--init",
            "--env",
            "TINI_KILL_PROCESS_GROUP=1",
        ])
        .args(["--label", &run.label, "--platform", &run.docker])
        .args(["--env", "CARGO_BUILD_JOBS"])
        .args(["--volume", &volume(&input.0, "/in:ro")])
        .args(["--volume", &volume(&out, "/out")])
        .args(["--volume", &cache("target", "/target")])
        .args(["--volume", &cache("cargo", "/usr/local/cargo/registry")])
        .args(["--volume", &cache("cache", "/root/.cache")])
        .args([
            "--entrypoint",
            "bash",
            &run.image,
            "/usr/local/bin/hyprlayer-build-server",
        ])
        .run_tee(None);
    built.context(
        "the hyprlayer-server build failed in the Linux builder container (output above)",
    )?;
    if dry_run() {
        return Ok(String::new());
    }
    log.lines()
        .filter_map(|l| l.trim_end().strip_prefix("SERVER_VERSION="))
        .next_back()
        .map(str::to_string)
        .context("the Linux builder printed no SERVER_VERSION")
}

/// Renders each AUR package's .SRCINFO with Arch's makepkg, which only an Arch image has.
fn srcinfo(root: &Path, label: &str, out: &Path) -> Result<()> {
    let dirs: Vec<String> = match dry_run() {
        true => vec!["aur/<each package>".into()],
        false => {
            let mut dirs: Vec<String> = std::fs::read_dir(out.join("aur"))
                .context("the Linux build left no aur/ packages")?
                .filter_map(|e| e.ok())
                .filter(|e| e.path().is_dir())
                .map(|e| format!("aur/{}", e.file_name().to_string_lossy()))
                .collect();
            dirs.sort();
            dirs
        }
    };
    ui::say("rendering .SRCINFO with Arch's makepkg");
    Cmd::new("docker")
        .args(["build", "--quiet", "--platform", "linux/amd64"])
        .args(["--tag", "hyprlayer-builder/aur"])
        .arg(root.join("scripts/builders/aur"))
        .run_quiet()?;
    Cmd::new("docker")
        .args(["run", "--rm", "--init", "--label", label])
        .args([
            "--platform",
            "linux/amd64",
            "--volume",
            &volume(out, "/out"),
        ])
        .arg("hyprlayer-builder/aur")
        .args(dirs.iter().map(|d| format!("/out/{d}")))
        .run()?;
    if dry_run() {
        return Ok(());
    }
    match dirs
        .iter()
        .find(|d| std::fs::metadata(out.join(d).join(".SRCINFO")).map_or(true, |m| m.len() == 0))
    {
        Some(d) => bail!("makepkg produced no {d}/.SRCINFO"),
        None => Ok(()),
    }
}

/// Removes the containers carrying `label`: a run stopped before its `docker run --rm` could.
pub fn remove_containers(label: &str) {
    let ids = Cmd::new("docker")
        .args(["ps", "-aq", "--filter", &format!("label={label}")])
        .timeout(30)
        .read()
        .unwrap_or_default();
    if !ids.trim().is_empty() {
        let _ = Cmd::new("docker")
            .args(["rm", "-f"])
            .args(ids.split_whitespace())
            .timeout(60)
            .run_quiet();
    }
}
