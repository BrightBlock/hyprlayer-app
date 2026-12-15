//! mise.toml's pinned Zig first on PATH, and Zig's package cache seeded from vendor/zig-pkg, so ghostty-vt's
//! build neither picks up another Zig nor fetches (scripts/zig.sh does the same for the bash scripts).
//! PATH, not ZIG: ghostty-vt's build script reruns whenever ZIG changes.

use crate::cmd::Cmd;
use crate::config::env;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

pub fn setup(root: &Path) -> Result<()> {
    let mise = std::fs::read_to_string(root.join("mise.toml"))?;
    let pin = mise
        .lines()
        .find_map(|l| l.strip_prefix("zig = \"").and_then(|r| r.strip_suffix('"')))
        .context("no zig pin in mise.toml")?
        .to_string();
    let version = |zig: &Path| {
        Cmd::new(zig.to_string_lossy())
            .arg("version")
            .read()
            .unwrap_or_default()
    };
    // mise's own install of the pin before a bare `zig`: a mise shim on PATH picks its version from the
    // mise.toml of the dir it runs in, and a build script runs zig from its target dir, which for dev-install's
    // clone is outside any mise.toml, so the shim would run mise's global Zig there.
    let installed = mise_zig_dir(&pin)
        .map(|dir| match dir.join("bin/zig").exists() {
            true => dir.join("bin"),
            false => dir,
        })
        .filter(|bin| bin.join("zig").exists() || bin.join("zig.exe").exists());
    let zig = match (env("ZIG").map(PathBuf::from), installed) {
        (Some(zig), _) => zig,
        (None, Some(bin)) => {
            let path = crate::config::env_os("PATH").unwrap_or_default();
            let joined = std::env::join_paths(
                std::iter::once(bin.clone()).chain(std::env::split_paths(&path)),
            )?;
            crate::config::set_env("PATH", joined);
            bin.join("zig")
        }
        (None, None) if version(Path::new("zig")) == pin => PathBuf::from("zig"),
        (None, None) => bail!(
            "Zig {pin} (mise.toml's pin) is not installed: ZIG is unset, no Zig {pin} is on PATH, and mise has none or is not found. Run `mise install zig@{pin}`, or set ZIG"
        ),
    };
    if version(&zig) != pin {
        bail!("{} is not Zig {pin}", zig.display());
    }
    let cache = Cmd::new(zig.to_string_lossy())
        .arg("env")
        .read()?
        .lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix(".global_cache_dir = \"")
                .and_then(|r| r.strip_suffix("\","))
                .map(PathBuf::from)
        })
        .context("`zig env` names no global cache dir")?
        .join("p");
    std::fs::create_dir_all(&cache)?;
    std::fs::read_dir(root.join("vendor/zig-pkg"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.to_string_lossy().ends_with(".tar.gz"))
        .filter(|p| p.file_name().is_some_and(|n| !cache.join(n).exists()))
        .try_for_each(|p| {
            std::fs::copy(&p, cache.join(p.file_name().expect("a file name"))).map(drop)
        })?;
    Ok(())
}

/// Where mise installed Zig `pin`: `mise where`, with mise found off PATH too (a plain ssh session often lacks
/// it), else mise's install dir when mise itself is not found. scripts/zig.sh's hl_zig_dir does the same.
fn mise_zig_dir(pin: &str) -> Option<PathBuf> {
    let home = crate::config::home();
    let mise = env("MISE_INSTALL_PATH")
        .map(PathBuf::from)
        .into_iter()
        .chain(crate::cmd::have("mise").then(|| PathBuf::from("mise")))
        .chain([
            home.join(".local/bin/mise"),
            home.join(".local/share/mise/bin/mise"),
            PathBuf::from("/usr/local/bin/mise"),
            PathBuf::from("/opt/homebrew/bin/mise"),
        ])
        .find(|m| m == Path::new("mise") || m.is_file());
    match mise {
        Some(mise) => Cmd::new(mise.to_string_lossy())
            .args(["where", &format!("zig@{pin}")])
            .read()
            .ok()
            .map(PathBuf::from),
        None => Some(
            env("MISE_DATA_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".local/share/mise"))
                .join("installs/zig")
                .join(pin),
        )
        .filter(|dir| dir.is_dir()),
    }
}
