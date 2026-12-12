//! The Linux and Windows legs: each builds a `git archive` of HEAD (`builders::desktop`), Linux in its container
//! and Windows compiled natively on the Windows build host over ssh, then signed and packed in its container. A
//! leg is reused while its out dir's `.source` names the same source.

use crate::cmd::{dry_run, Cmd};
use crate::config::env;
use crate::files;
use crate::ui;
use anyhow::Result;
use std::path::Path;

/// Whether the Windows build in `dir` is Authenticode signed, as its `.source` records.
pub fn built_signed(dir: &Path) -> bool {
    files::read(&dir.join(".source")).is_some_and(|s| s.contains(" signed by "))
}

/// Whether `dir` already holds a build of `source`.
pub fn built(dir: &Path, source: &str) -> bool {
    files::read(&dir.join(".source")).as_deref() == Some(source)
}

/// How this run signs the Windows build, from the six Authenticode variables (docs/RELEASING.md).
pub enum WindowsSigning {
    Signed {
        account: String,
        profile: String,
    },
    Unsigned,
    /// Some set and some not: a mistake that would otherwise ship an unsigned build.
    Half(Vec<&'static str>),
}

pub const WINDOWS_SIGNING_VARS: [&str; 6] = [
    "AZURE_TENANT_ID",
    "AZURE_CLIENT_ID",
    "AZURE_CLIENT_SECRET",
    "HYPRLAYER_SIGNING_ENDPOINT",
    "HYPRLAYER_SIGNING_ACCOUNT",
    "HYPRLAYER_SIGNING_PROFILE",
];

pub fn windows_signing() -> WindowsSigning {
    let missing: Vec<&str> = WINDOWS_SIGNING_VARS
        .iter()
        .copied()
        .filter(|v| env(v).is_none())
        .collect();
    match missing.len() {
        0 => WindowsSigning::Signed {
            account: env("HYPRLAYER_SIGNING_ACCOUNT").unwrap_or_default(),
            profile: env("HYPRLAYER_SIGNING_PROFILE").unwrap_or_default(),
        },
        n if n == WINDOWS_SIGNING_VARS.len() => WindowsSigning::Unsigned,
        _ => WindowsSigning::Half(missing),
    }
}

impl WindowsSigning {
    /// Part of what makes a kept Windows build current: new credentials rebuild an unsigned one.
    pub fn describe(&self) -> String {
        match self {
            WindowsSigning::Signed { account, profile } => format!("signed by {account}/{profile}"),
            _ => "no Authenticode".into(),
        }
    }
}

/// leg <platform> <out> <source> <features>: builds unless <out> holds a build of <source>.
pub fn leg(
    root: &Path,
    platform: &str,
    out: &Path,
    source: &str,
    features: &str,
    rebuild: bool,
) -> Result<()> {
    if !rebuild && built(out, source) {
        ui::ok(format!("reusing the {platform} build"));
        return Ok(());
    }
    if !dry_run() {
        std::fs::create_dir_all(out)?;
        let _ = std::fs::remove_file(out.join(".source"));
    }
    let tarball = std::env::temp_dir().join(format!(
        "hyprlayer-src-{platform}-{}.tgz",
        std::process::id()
    ));
    let _removes = {
        let tarball = tarball.clone();
        crate::cleanup::on_exit(format!("{} is removed", tarball.display()), move || {
            let _ = std::fs::remove_file(&tarball);
        })
    };
    Cmd::new("git")
        .arg("-C")
        .arg(root)
        .args(["archive", "--format=tar.gz", "-o"])
        .arg(&tarball)
        .arg("HEAD")
        .run()?;
    crate::builders::desktop(
        root,
        crate::builders::Platform::parse(platform)?,
        features,
        &tarball,
        out,
    )?;
    if !dry_run() {
        files::write(&out.join(".source"), &format!("{source}\n"))?;
    }
    Ok(())
}
