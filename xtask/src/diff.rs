use crate::git::git;
use anyhow::{Context, Result};
use std::path::Path;
use std::process::{Command, Stdio};

const BASES: &[&str] = &["origin/main", "main"];

#[derive(Debug, Clone)]
pub struct ChangedFile {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
}

pub fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
}

pub fn is_generated(src: &str) -> bool {
    src.lines().take(10).any(|line| line.contains("@generated"))
}

pub fn resolve_base(root: &Path, base: Option<&str>, head: Option<&str>) -> Option<String> {
    let target = head.unwrap_or("HEAD");
    base.map(str::to_string).or_else(|| {
        BASES
            .iter()
            .find_map(|r| git(root).args(["merge-base", target, r]).read().ok())
    })
}

fn git_stdout_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new("git")
        .args(["-C", &root.to_string_lossy()])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("git {} failed: {}", args.join(" "), stderr.trim());
    }
    Ok(out.stdout)
}

fn parse_name_status_z(bytes: &[u8]) -> Vec<ChangedFile> {
    let mut fields = bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| normalize_path(&String::from_utf8_lossy(s)));
    std::iter::from_fn(|| {
        let status = fields.next()?;
        match status.chars().next()? {
            'R' | 'C' => Some(ChangedFile {
                old_path: Some(fields.next()?),
                new_path: Some(fields.next()?),
            }),
            'A' => Some(ChangedFile {
                old_path: None,
                new_path: Some(fields.next()?),
            }),
            'D' => Some(ChangedFile {
                old_path: Some(fields.next()?),
                new_path: None,
            }),
            _ => {
                let path = fields.next()?;
                Some(ChangedFile {
                    old_path: Some(path.clone()),
                    new_path: Some(path),
                })
            }
        }
    })
    .collect()
}

pub fn changed_rust_files(root: &Path, base: &str, head: Option<&str>) -> Result<Vec<ChangedFile>> {
    let args: Vec<&str> = [
        "diff",
        "-M",
        "-z",
        "--name-status",
        "--no-color",
        "--no-ext-diff",
        base,
    ]
    .into_iter()
    .chain(head)
    .chain(["--", "*.rs", ":(exclude)vendor"])
    .collect();
    let tracked = parse_name_status_z(&git_stdout_bytes(root, &args)?);
    let untracked = match head {
        Some(_) => Vec::new(),
        None => git_stdout_bytes(
            root,
            &[
                "ls-files",
                "-z",
                "--others",
                "--exclude-standard",
                "--",
                "*.rs",
                ":(exclude)vendor",
            ],
        )?
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| ChangedFile {
            old_path: None,
            new_path: Some(normalize_path(&String::from_utf8_lossy(s))),
        })
        .collect(),
    };
    Ok(tracked.into_iter().chain(untracked).collect())
}

pub fn read_at_rev(root: &Path, rev: &str, path: &str) -> Option<String> {
    let spec = format!("{rev}:{}", normalize_path(path));
    Command::new("git")
        .args(["-C", &root.to_string_lossy(), "show", &spec])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
}

pub fn read_after(root: &Path, head: Option<&str>, path: &str) -> Option<String> {
    match head {
        Some(rev) => read_at_rev(root, rev, path),
        None => std::fs::read_to_string(root.join(path)).ok(),
    }
}
