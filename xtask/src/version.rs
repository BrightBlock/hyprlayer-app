//! The desktop's version spellings, as scripts/desktop/version.sh (which the builder containers run) has them:
//! x.y.z, x.y.z-rc.N and x.y.z-rc.N.M, a point release of rc.N.

use anyhow::{Context, Result, bail};
use std::cmp::Ordering;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// The candidate number and its point release.
    pub rc: Option<(u64, Option<u64>)>,
}

impl Version {
    pub fn is_rc(&self) -> bool {
        self.rc.is_some()
    }

    fn key(&self) -> (u64, u64, u64, u8, u64, u64) {
        match self.rc {
            Some((n, point)) => (self.major, self.minor, self.patch, 0, n, point.unwrap_or(0)),
            None => (self.major, self.minor, self.patch, 1, 0, 0),
        }
    }

    /// What a cut of `bump` (rc, promote, patch, minor, major or a version) makes after `newest`.
    pub fn next(bump: &str, newest: Version) -> Result<Version> {
        let Version {
            major,
            minor,
            patch,
            rc,
        } = newest;
        let base = Version {
            major,
            minor,
            patch,
            rc: None,
        };
        Ok(match (bump, rc) {
            ("rc", Some((n, _))) => Version {
                rc: Some((n + 1, None)),
                ..base
            },
            ("rc", None) => Version {
                minor: minor + 1,
                patch: 0,
                rc: Some((1, None)),
                ..base
            },
            ("promote", Some(_)) => base,
            ("promote", None) => {
                bail!("{newest} is not a release candidate, so there is nothing to promote")
            }
            ("patch" | "minor" | "major", Some(_)) => {
                bail!("{newest} is a release candidate: promote it or cut another rc")
            }
            ("patch", None) => Version {
                patch: patch + 1,
                ..base
            },
            ("minor", None) => Version {
                minor: minor + 1,
                patch: 0,
                ..base
            },
            ("major", None) => Version {
                major: major + 1,
                minor: 0,
                patch: 0,
                ..base
            },
            (named, _) => {
                let v: Version = named.parse()?;
                if v <= newest {
                    bail!("{v} is not above {newest}");
                }
                v
            }
        })
    }

    /// The AUR pkgver: 0.10.0-rc.1 is 0.10.0rc1 and 0.10.0-rc.3.1 is 0.10.0rc3.1, both below 0.10.0 by vercmp.
    pub fn pkgver(&self) -> String {
        let rc = match self.rc {
            Some((n, Some(p))) => format!("rc{n}.{p}"),
            Some((n, None)) => format!("rc{n}"),
            None => String::new(),
        };
        format!("{}.{}.{}{rc}", self.major, self.minor, self.patch)
    }

    /// A release asset's file name, in ASCII and the semver spelling: GitHub rewrites ~ and spaces.
    pub fn asset(&self, kind: Asset, prefix: &str) -> String {
        match kind {
            Asset::Dmg => format!("{prefix}_{self}_aarch64.dmg"),
            Asset::AppTarball => format!("{prefix}_{self}_aarch64.app.tar.gz"),
            Asset::Setup => format!("{prefix}_{self}_x64-setup.exe"),
            Asset::Deb => format!("{prefix}_{self}_amd64.deb"),
            Asset::Rpm => format!("{prefix}-{self}.x86_64.rpm"),
        }
    }

    /// crates/hyprlayer-desktop/Cargo.toml's own version.
    pub fn current(root: &Path) -> Result<Version> {
        let path = root.join("crates/hyprlayer-desktop/Cargo.toml");
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        version_line(&text)
            .context("crates/hyprlayer-desktop/Cargo.toml has no version line of its own")?
            .parse()
    }

    /// The greatest version among `items`; other spellings are skipped.
    pub fn newest<'a>(items: impl IntoIterator<Item = &'a str>) -> Option<Version> {
        items.into_iter().filter_map(|s| s.parse().ok()).max()
    }
}

#[derive(Clone, Copy)]
pub enum Asset {
    Dmg,
    AppTarball,
    Setup,
    Deb,
    Rpm,
}

/// The first `version = "…"` line of a Cargo.toml: its [package] one.
pub fn version_line(toml: &str) -> Option<&str> {
    toml.lines().find_map(|line| {
        line.strip_prefix("version = \"")
            .and_then(|rest| rest.strip_suffix('"'))
    })
}

/// Stamps build metadata `suffix` (`+dev.<count>.<sha>`) onto the server's and the desktop's versions, in their
/// Cargo.toml and in Cargo.lock (the builds run --locked), and returns the desktop's new version. The server takes
/// the same suffix so its remote slot never collides with the release's.
pub fn stamp_dev(root: &Path, suffix: &str) -> Result<String> {
    if !suffix.starts_with('+') {
        bail!("'{suffix}' is not build metadata (+...)");
    }
    stamp(
        root,
        "hyprlayer-server",
        "crates/hyprlayer-server/Cargo.toml",
        suffix,
    )?;
    stamp(
        root,
        "hyprlayer-desktop",
        "crates/hyprlayer-desktop/Cargo.toml",
        suffix,
    )
}

fn stamp(root: &Path, package: &str, manifest: &str, suffix: &str) -> Result<String> {
    let path = root.join(manifest);
    let text = std::fs::read_to_string(&path).with_context(|| format!("cannot read {manifest}"))?;
    let base = version_line(&text)
        .with_context(|| format!("{manifest} has no version line"))?
        .split('+')
        .next()
        .unwrap_or_default();
    let new = format!("{base}{suffix}");
    let line = format!("version = \"{new}\"");
    // The first version line is the [package] one.
    let mut done = false;
    let stamped = map_lines(&text, |l| match !done && l.starts_with("version = ") {
        true => {
            done = true;
            line.clone()
        }
        false => l.to_string(),
    });
    let lock_path = root.join("Cargo.lock");
    let lock = std::fs::read_to_string(&lock_path).context("cannot read Cargo.lock")?;
    let name = format!("name = \"{package}\"");
    let mut prev = String::new();
    let locked = map_lines(&lock, |l| {
        let out = match prev == name && l.starts_with("version = ") {
            true => line.clone(),
            false => l.to_string(),
        };
        prev = l.to_string();
        out
    });
    if !locked.contains(&format!("{name}\n{line}\n")) {
        bail!("Cargo.lock did not take {package} {new}");
    }
    std::fs::write(&path, stamped)?;
    std::fs::write(&lock_path, locked)?;
    Ok(new)
}

/// `text` with each line passed through `f`, keeping its line endings as \n.
fn map_lines(text: &str, mut f: impl FnMut(&str) -> String) -> String {
    text.lines().map(|l| f(l) + "\n").collect()
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key().cmp(&other.key())
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl FromStr for Version {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let invalid = || anyhow::anyhow!("'{s}' is not x.y.z, x.y.z-rc.N or x.y.z-rc.N.M");
        // No leading zeros, and N and M start at 1.
        let number = |part: &str, min: u64| -> Result<u64> {
            let ok = !part.is_empty()
                && part.chars().all(|c| c.is_ascii_digit())
                && (part == "0" || !part.starts_with('0'));
            ok.then(|| part.parse().ok())
                .flatten()
                .filter(|n| *n >= min)
                .ok_or_else(invalid)
        };
        let (core, rc) = match s.split_once("-rc.") {
            Some((core, rc)) => (core, Some(rc)),
            None => (s, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        let [major, minor, patch] = parts.as_slice() else {
            return Err(invalid());
        };
        let rc = rc
            .map(|rc| match rc.split('.').collect::<Vec<_>>().as_slice() {
                [n] => Ok((number(n, 1)?, None)),
                [n, point] => Ok((number(n, 1)?, Some(number(point, 1)?))),
                _ => Err(invalid()),
            })
            .transpose()?;
        Ok(Version {
            major: number(major, 0)?,
            minor: number(minor, 0)?,
            patch: number(patch, 0)?,
            rc,
        })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        match self.rc {
            Some((n, Some(p))) => write!(f, "-rc.{n}.{p}"),
            Some((n, None)) => write!(f, "-rc.{n}"),
            None => Ok(()),
        }
    }
}
