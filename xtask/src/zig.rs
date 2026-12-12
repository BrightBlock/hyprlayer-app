//! mise.toml's pinned Zig first on PATH, and Zig's package cache seeded from vendor/zig-pkg, so ghostty-vt's
//! build neither picks up another Zig nor fetches (scripts/zig.sh does the same for the bash scripts).
//! PATH, not ZIG: ghostty-vt's build script reruns whenever ZIG changes.

use crate::cmd::Cmd;
use crate::config::env;
use anyhow::{bail, Context, Result};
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
    let zig = match env("ZIG").map(PathBuf::from) {
        Some(zig) => zig,
        None if version(Path::new("zig")) == pin => PathBuf::from("zig"),
        None => {
            let dir = Cmd::new("mise")
                .args(["where", &format!("zig@{pin}")])
                .read()
                .map(PathBuf::from)
                .with_context(|| format!("Zig {pin} (mise.toml's pin) is not installed: run `mise install zig@{pin}`, or set ZIG"))?;
            let bin = if dir.join("bin/zig").exists() {
                dir.join("bin")
            } else {
                dir
            };
            let path = std::env::var_os("PATH").unwrap_or_default();
            let joined = std::env::join_paths(
                std::iter::once(bin.clone()).chain(std::env::split_paths(&path)),
            )?;
            std::env::set_var("PATH", joined);
            bin.join("zig")
        }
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
