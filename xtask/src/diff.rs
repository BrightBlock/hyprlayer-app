use crate::git::{commit_of, git, is_ancestor};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use syn::UseTree;

const BASES: &[&str] = &["origin/main", "main"];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ImportPath {
    pub segments: Vec<String>,
    pub glob: bool,
}

#[derive(Debug, Default, Clone)]
pub struct ImportSet {
    exact: BTreeSet<Vec<String>>,
    globs: BTreeSet<Vec<String>>,
}

impl ImportSet {
    pub fn insert(&mut self, path: &ImportPath) {
        if path.glob {
            self.globs.insert(path.segments.clone());
        } else {
            self.exact.insert(path.segments.clone());
        }
    }

    pub fn is_covered(&self, path: &ImportPath) -> bool {
        let by_glob = self
            .globs
            .iter()
            .any(|prefix| path.segments.starts_with(prefix.as_slice()));
        if path.glob {
            by_glob
        } else {
            by_glob || self.exact.contains(&path.segments)
        }
    }
}

#[derive(Debug, Clone)]
pub struct RawUse {
    pub segments: Vec<String>,
    pub glob: bool,
    pub rename: Option<(String, usize)>,
    pub line: usize,
}

pub fn flatten_use_tree(tree: &UseTree) -> Vec<RawUse> {
    let mut prefix = Vec::new();
    let mut out = Vec::new();
    walk_use_tree(tree, &mut prefix, &mut out);
    out
}

fn push_use_leaf(
    prefix: &mut Vec<String>,
    ident: String,
    line: usize,
    rename: Option<(String, usize)>,
    out: &mut Vec<RawUse>,
) {
    let pushed = ident != "self";
    if pushed {
        prefix.push(ident);
    }
    out.push(RawUse {
        segments: prefix.clone(),
        glob: false,
        rename,
        line,
    });
    if pushed {
        prefix.pop();
    }
}

fn walk_use_tree(tree: &UseTree, prefix: &mut Vec<String>, out: &mut Vec<RawUse>) {
    match tree {
        UseTree::Path(p) => {
            prefix.push(p.ident.to_string());
            walk_use_tree(&p.tree, prefix, out);
            prefix.pop();
        }
        UseTree::Group(g) => {
            for item in &g.items {
                walk_use_tree(item, prefix, out);
            }
        }
        UseTree::Name(n) => {
            push_use_leaf(
                prefix,
                n.ident.to_string(),
                n.ident.span().start().line,
                None,
                out,
            );
        }
        UseTree::Rename(r) => {
            let rename = (r.rename.to_string(), r.rename.span().start().line);
            push_use_leaf(
                prefix,
                r.ident.to_string(),
                r.ident.span().start().line,
                Some(rename),
                out,
            );
        }
        UseTree::Glob(g) => out.push(RawUse {
            segments: prefix.clone(),
            glob: true,
            rename: None,
            line: g.star_token.span.start().line,
        }),
    }
}

#[derive(Debug, Clone)]
pub struct ChangedFile {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RevertDiff {
    pub sha: String,
    pub parent: String,
    pub files: Vec<ChangedFile>,
}

pub struct FileStore {
    blobs: BTreeMap<(String, String), Option<String>>,
}

pub fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
}

pub fn is_generated(src: &str) -> bool {
    src.lines().take(10).any(|line| line.contains("@generated"))
}

pub fn resolve_base(root: &Path, base: Option<&str>, head: Option<&str>) -> Result<Option<String>> {
    if let Some(explicit) = base {
        return Ok(Some(explicit.to_string()));
    }
    let target = head.unwrap_or("HEAD");
    if let Some(base_ref) = std::env::var("GITHUB_BASE_REF")
        .ok()
        .filter(|v| !v.is_empty())
    {
        let remote_ref = format!("origin/{base_ref}");
        let bytes = git_stdout_bytes(root, &["merge-base", target, &remote_ref])
            .with_context(|| format!("GITHUB_BASE_REF={base_ref} requires {remote_ref}"))?;
        return Ok(Some(String::from_utf8_lossy(&bytes).trim().to_string()));
    }
    Ok(BASES
        .iter()
        .find_map(|r| git(root).args(["merge-base", target, r]).read().ok()))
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
        bail!("git {} failed: {}", args.join(" "), stderr.trim());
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

fn parse_revert_sha(line: &str) -> Option<&str> {
    let sha = line
        .strip_prefix("This reverts commit ")?
        .strip_suffix('.')?;
    ((7..=64).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit())).then_some(sha)
}

pub fn revert_diffs(root: &Path, base: &str, head: Option<&str>) -> Result<Vec<RevertDiff>> {
    let range = format!("{base}..{}", head.unwrap_or("HEAD"));
    let log = git_stdout_bytes(root, &["log", "--format=%B", &range])?;
    let text = String::from_utf8_lossy(&log);
    let mut seen = BTreeSet::new();
    text.lines()
        .filter_map(parse_revert_sha)
        .filter_map(|raw| commit_of(root, raw))
        .filter(|sha| seen.insert(sha.clone()))
        .filter(|sha| is_ancestor(root, sha, base))
        .filter_map(|sha| commit_of(root, &format!("{sha}^")).map(|parent| (sha, parent)))
        .map(|(sha, parent)| {
            let files = changed_rust_files(root, &parent, Some(&sha))?;
            Ok(RevertDiff { sha, parent, files })
        })
        .collect()
}

pub fn collect_specs(
    base: &str,
    head: Option<&str>,
    files: &[ChangedFile],
    reverts: &[RevertDiff],
    keep: impl Fn(&str) -> bool,
) -> Vec<(String, String)> {
    let keep = &keep;
    let main_specs = files.iter().flat_map(|f| {
        let old = f
            .old_path
            .as_deref()
            .filter(|p| keep(p))
            .map(|p| (base.to_string(), normalize_path(p)));
        let new = head
            .zip(f.new_path.as_deref().filter(|p| keep(p)))
            .map(|(h, p)| (h.to_string(), normalize_path(p)));
        old.into_iter().chain(new)
    });
    let revert_specs = reverts.iter().flat_map(|r| {
        r.files.iter().flat_map(move |f| {
            let old = f
                .old_path
                .as_deref()
                .filter(|p| keep(p))
                .map(|p| (r.parent.clone(), normalize_path(p)));
            let new = f
                .new_path
                .as_deref()
                .filter(|p| keep(p))
                .map(|p| (r.sha.clone(), normalize_path(p)));
            old.into_iter().chain(new)
        })
    });
    main_specs.chain(revert_specs).collect()
}

fn read_batch_entry(reader: &mut impl BufRead) -> Result<Option<Option<String>>> {
    let mut header = String::new();
    if reader.read_line(&mut header)? == 0 {
        return Ok(None);
    }
    let line = header.trim_end_matches(['\r', '\n']);
    if line.ends_with(" missing") {
        return Ok(Some(None));
    }
    let parts: Vec<&str> = line.split_ascii_whitespace().collect();
    let [_, kind, size_str] = parts.as_slice() else {
        bail!("unexpected git cat-file header: {line}");
    };
    let size: usize = size_str
        .parse()
        .with_context(|| format!("invalid git cat-file size: {line}"))?;
    let mut buf = vec![0u8; size];
    reader.read_exact(&mut buf)?;
    let mut trailing = [0u8; 1];
    reader.read_exact(&mut trailing)?;
    let content = (*kind == "blob").then(|| String::from_utf8_lossy(&buf).into_owned());
    Ok(Some(content))
}

fn read_worktree(root: &Path, path: &str) -> Result<Option<String>> {
    match std::fs::read_to_string(root.join(path)) {
        Ok(src) => Ok(Some(src)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("reading {path}")),
    }
}

type BlobKey = (String, String);

fn write_batch_specs(mut stdin: std::process::ChildStdin, unique: &[BlobKey]) {
    for (rev, path) in unique {
        if writeln!(stdin, "{rev}:{path}").is_err() {
            break;
        }
    }
}

fn read_all_entries(
    stdout: std::process::ChildStdout,
    unique: &[BlobKey],
) -> Result<BTreeMap<BlobKey, Option<String>>> {
    let mut reader = BufReader::new(stdout);
    let mut parsed = BTreeMap::new();
    for key in unique {
        match read_batch_entry(&mut reader)? {
            Some(content) => {
                parsed.insert(key.clone(), content);
            }
            None => break,
        }
    }
    Ok(parsed)
}

fn run_cat_file_batch(
    root: &Path,
    unique: &[BlobKey],
) -> Result<BTreeMap<BlobKey, Option<String>>> {
    let mut child = Command::new("git")
        .args(["-C", &root.to_string_lossy(), "cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running git cat-file --batch")?;
    let stdin = child.stdin.take().context("taking git cat-file stdin")?;
    let stdout = child.stdout.take().context("taking git cat-file stdout")?;
    let mut stderr = child.stderr.take().context("taking git cat-file stderr")?;

    let (read_res, err_text) = std::thread::scope(|s| {
        let writer = s.spawn(move || write_batch_specs(stdin, unique));
        let err_reader = s.spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        });
        let read_res = read_all_entries(stdout, unique);
        let _ = writer.join();
        let err_text = err_reader.join().unwrap_or_default();
        (read_res, err_text)
    });

    let status = child.wait().context("waiting for git cat-file --batch")?;
    if !status.success() {
        bail!("git cat-file --batch failed: {}", err_text.trim());
    }
    let parsed = read_res?;
    if parsed.len() != unique.len() {
        bail!(
            "git cat-file --batch returned {} of {} entries: {}",
            parsed.len(),
            unique.len(),
            err_text.trim()
        );
    }
    Ok(parsed)
}

impl FileStore {
    pub fn load(root: &Path, specs: &[(String, String)]) -> Result<Self> {
        let unique: Vec<(String, String)> = specs
            .iter()
            .map(|(rev, path)| (rev.clone(), normalize_path(path)))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if unique.is_empty() {
            return Ok(Self {
                blobs: BTreeMap::new(),
            });
        }
        if let Some((rev, path)) = unique
            .iter()
            .find(|(r, p)| r.contains(['\n', '\r']) || p.contains(['\n', '\r']))
        {
            bail!("git cat-file spec contains a newline: {rev}:{path}");
        }
        Ok(Self {
            blobs: run_cat_file_batch(root, &unique)?,
        })
    }

    pub fn at_rev(&self, rev: &str, path: &str) -> Option<&str> {
        self.blobs
            .get(&(rev.to_string(), normalize_path(path)))
            .and_then(Option::as_deref)
    }

    pub fn after(&self, root: &Path, head: Option<&str>, path: &str) -> Result<Option<String>> {
        match head {
            Some(rev) => Ok(self.at_rev(rev, path).map(str::to_string)),
            None => read_worktree(root, path),
        }
    }
}
