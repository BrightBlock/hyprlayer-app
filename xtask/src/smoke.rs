//! The Linux smoke test: installs the desktop's packages on clean distro containers, each running
//! scripts/desktop/smoke-linux-host.sh, which checks what they laid down and on Arch launches the app under Xvfb
//! with software Vulkan until it reaches its server. The Windows one is `windows::smoke`.

use crate::cleanup::on_exit;
use crate::cmd::{Cmd, dry_run};
use crate::names::Names;
use crate::ui;
use crate::version::{Asset, Version};
use anyhow::{Result, bail};
use std::path::Path;

/// name, base image, how it installs
const TARGETS: [(&str, &str, &str); 5] = [
    ("ubuntu-24.04", "ubuntu:24.04", "deb"),
    ("debian-13", "debian:trixie-slim", "deb"),
    ("fedora", "fedora:latest", "rpm"),
    ("opensuse-leap-16.0", "opensuse/leap:16.0", "zypper"),
    ("arch", "archlinux:base-devel", "aur"),
];

/// Runs every distro at once on `pkgs`, a Linux build's out dir; each one's log goes in `out`.
pub fn linux(root: &Path, pkgs: &Path, out: &Path) -> Result<()> {
    let names = Names::load(root)?;
    let version = Version::current(root)?;
    let prefix = names.get("ASSET_PREFIX");
    let env = [
        ("VERSION", version.to_string()),
        ("DEB", version.asset(Asset::Deb, prefix)),
        ("RPM", version.asset(Asset::Rpm, prefix)),
        ("AUR", names.get("AUR_RC").to_string()),
        ("PACKAGE", names.get("LINUX_PACKAGE").to_string()),
        ("LIB_DIR", names.get("LINUX_LIB_DIR").to_string()),
        ("BIN", names.get("LINUX_BIN").to_string()),
        ("COMPAT_BIN", names.get("LINUX_COMPAT_BIN").to_string()),
        ("IDENTIFIER", names.get("IDENTIFIER").to_string()),
    ];
    let (pkgs, out) = match dry_run() {
        true => (std::path::absolute(pkgs)?, std::path::absolute(out)?),
        false => {
            std::fs::create_dir_all(out)?;
            (std::fs::canonicalize(pkgs)?, std::fs::canonicalize(out)?)
        }
    };
    let label = format!("hyprlayer-smoke.run=xtask-{}", std::process::id());
    let _containers = {
        let label = label.clone();
        on_exit("this run's smoke containers are removed", move || {
            crate::builders::remove_containers(&label)
        })
    };
    let host_script = root.join("scripts/desktop/smoke-linux-host.sh");
    let leg = |(name, base, mode): (&str, &str, &str)| -> Result<()> {
        let tag = format!("hyprlayer-smoke/{name}");
        let log = match dry_run() {
            true => tempfile_null()?,
            false => std::fs::File::create(out.join(format!("{name}.log")))?,
        };
        // A derived tag, because `docker run --platform` would re-point the shared base tag.
        Cmd::new("docker")
            .args([
                "build",
                "--quiet",
                "--platform",
                "linux/amd64",
                "-t",
                &tag,
                "-",
            ])
            .stdin(format!("FROM {base}\n"))
            .run_logged(&log)?;
        env.iter()
            .fold(
                Cmd::new("docker").args([
                    "run",
                    "--rm",
                    "--label",
                    &label,
                    "--platform",
                    "linux/amd64",
                ]),
                |cmd, (k, v)| cmd.args(["--env".to_string(), format!("{k}={v}")]),
            )
            .args(["--volume", &format!("{}:/pkg:ro", pkgs.display())])
            .args(["--volume", &format!("{}:/out", out.display())])
            .args([
                "--volume",
                &format!("{}:/smoke.sh:ro", host_script.display()),
            ])
            .args([&tag, "sh", "/smoke.sh", mode])
            .run_logged(&log)
    };
    // Each on its own thread; the results print in the table's order.
    let results: Vec<(&str, Result<()>)> = std::thread::scope(|scope| {
        TARGETS
            .map(|t| (t.0, scope.spawn(move || leg(t))))
            .into_iter()
            .map(|(name, handle)| {
                (
                    name,
                    handle
                        .join()
                        .unwrap_or_else(|_| bail!("the {name} leg panicked")),
                )
            })
            .collect()
    });
    if dry_run() {
        return Ok(());
    }
    let failed: Vec<&str> = results
        .iter()
        .filter_map(|(name, result)| {
            let log = out.join(format!("{name}.log"));
            match result {
                Ok(()) => ui::ok(*name),
                Err(_) => ui::fail(format!("{name}: {}", log.display())),
            }
            std::fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .filter(|l| l.starts_with("PASS") || l.starts_with("FAIL"))
                .for_each(|l| println!("    {l}"));
            result.is_err().then_some(*name)
        })
        .collect();
    match failed.is_empty() {
        true => Ok(()),
        false => bail!("the Linux smoke test failed on {}", failed.join(", ")),
    }
}

/// Somewhere a dry run's leg can "log" to.
fn tempfile_null() -> Result<std::fs::File> {
    Ok(std::fs::OpenOptions::new()
        .write(true)
        .open(if cfg!(windows) { "NUL" } else { "/dev/null" })?)
}
