use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use git2::{Commit, Oid, Repository, RepositoryInitOptions};

use super::THOUGHTS_DIR;
use super::thoughts_links::is_junction;

const SAFE_GIT: [u64; 3] = [2, 54, 0];
pub(super) const OUTER_RULE: &str = "/thoughts/";
const ARCHIVED: &str = "/archived-contexts/";
const INNER_RULE: &str = "*";
const LOCK_FILE: &str = "index.lock";
// WHY: the CLI's file too, one full commit id per line, so neither side repeats the other's check.
const RECORD: &str = "hyprlayer-notes-check";
const LOCK_TEXT: &str = "Hyprlayer keeps this file here on purpose. It stops Git from deleting your notes. Please don't remove it.\n";
pub(crate) const LEAVE_LOCK: &str = "Leave that file there: it keeps Git away from your notes. Run the sync from the project's folder instead.";
const DEVELOPER_MODE: &str = "turn on Developer Mode (Settings > System > For developers)";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unprotected {
    #[error("Git {found} can delete your notes when it removes a worktree.")]
    GitTooOld { found: String },

    #[error("Git tracks files under `thoughts/` here, so it can delete your notes.")]
    Tracked,

    #[error(
        "`{branch}` has files under `thoughts/`. Checking it out or merging it here can overwrite or delete your notes."
    )]
    Branch { branch: String },

    #[error(
        "Older commits on `{branch}` have files under `thoughts/`. Checking one out here can overwrite or delete your notes."
    )]
    History { branch: String },

    #[error("An ignore rule in this project brings `thoughts/` back, so Git can reach your notes.")]
    Reincluded,

    #[error(
        "`thoughts/` here is a repository or notes folder of its own, so links in it can't be protected from Git."
    )]
    OwnRepo,

    #[error("`thoughts/` here is a link or a file, so links in it can't be protected from Git.")]
    NotAFolder,

    #[error("{} is not on a local drive, and Windows only allows real links there.", .path.display())]
    NotLocal { path: PathBuf },

    #[error(
        "This is a partial clone, so Hyprlayer can't tell whether a branch holds files under `thoughts/`."
    )]
    PartialClone,

    #[error(
        "This folder isn't the top of its repository, so links in it can't be protected from Git."
    )]
    NotTheTop,

    #[error(
        "This worktree is inside another Git checkout. Once it is removed, Git there can delete your notes."
    )]
    InsideAnother,

    #[error("{} keeps Git away from your notes, and it couldn't be written: {detail}", .path.display())]
    Unwritable { path: PathBuf, detail: String },

    #[error("Hyprlayer couldn't check this project's Git data for notes: {detail}")]
    Unreadable { detail: String },
}

impl Unprotected {
    pub fn remedy(&self) -> String {
        let or_real_links = |first: &str| format!("{first}, or {DEVELOPER_MODE}.");
        match self {
            Unprotected::GitTooOld { .. } => or_real_links("Update Git to 2.54 or newer"),
            Unprotected::Tracked => or_real_links("Run `git rm -r --cached thoughts`"),
            Unprotected::Branch { branch } => {
                or_real_links(&format!("Don't check out or merge `{branch}` here"))
            }
            Unprotected::History { .. } => or_real_links("Don't check those commits out here"),
            Unprotected::Reincluded => or_real_links("Remove that rule"),
            Unprotected::OwnRepo => or_real_links("Move it somewhere else"),
            Unprotected::NotAFolder => "Replace it with an empty folder.".into(),
            Unprotected::NotLocal { .. } => {
                "Turn on Developer Mode (Settings > System > For developers).".into()
            }
            Unprotected::PartialClone => {
                or_real_links("Run `git fetch --refetch --no-filter` to get the rest")
            }
            Unprotected::NotTheTop => or_real_links("Use the repository's top folder"),
            Unprotected::InsideAnother => or_real_links("Put the worktree outside that folder"),
            Unprotected::Unwritable { .. } => or_real_links("Make it writable"),
            Unprotected::Unreadable { .. } => {
                or_real_links("Fix what `git status` reports in the project")
            }
        }
    }
}

type Checked<T> = std::result::Result<T, Unprotected>;

fn unreadable(e: impl std::fmt::Display) -> Unprotected {
    Unprotected::Unreadable {
        detail: e.to_string(),
    }
}

fn unwritable(path: &Path) -> impl Fn(std::io::Error) -> Unprotected + '_ {
    |e| Unprotected::Unwritable {
        path: path.to_path_buf(),
        detail: e.to_string(),
    }
}

pub(super) fn junctions(checkout: &Path) -> Vec<PathBuf> {
    let thoughts = checkout.join(THOUGHTS_DIR);
    if is_junction(&thoughts) {
        return vec![thoughts];
    }
    std::fs::read_dir(&thoughts)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_junction(path))
        .collect()
}

pub(super) fn real_folder(path: &Path) -> std::io::Result<bool> {
    std::fs::symlink_metadata(path).map(|meta| meta.is_dir() && !meta.is_symlink())
}

pub(super) fn protect(checkout: &Path, notes: &Path, git: Option<[u64; 3]>) -> Checked<()> {
    let repo = match Repository::open(checkout) {
        Ok(repo) => repo,
        Err(e) if e.code() != git2::ErrorCode::NotFound => return Err(unreadable(e)),
        Err(_) if Repository::discover(checkout).is_ok() => return Err(Unprotected::NotTheTop),
        Err(_) => return Ok(()),
    };
    let new = junctions(checkout).is_empty();
    let around = match checkouts_around(&repo, checkout) {
        Ok(around) if new && !around.is_empty() => return Err(Unprotected::InsideAnother),
        Err(e) if new => return Err(e),
        around => around,
    };
    let thoughts = checkout.join(THOUGHTS_DIR);
    let guard = Guard::of(&thoughts, notes)?;
    if guard == Guard::Ours {
        lock(&thoughts)?;
        keep_searchable(&thoughts);
    }
    safe_git(git)?;
    let exclude = exclude_of(&repo);
    let rules = read_rules(&exclude)?;
    let addition = (!holds(&rules, OUTER_RULE)).then(|| rule_after(&rules, OUTER_RULE));
    let ignored = format!(
        "{rules}{}\n{}",
        addition.as_deref().unwrap_or_default(),
        read_rules(&checkout.join(".gitignore"))?
    );
    if reincluded(&repo, &ignored).map_err(unreadable)? {
        return Err(Unprotected::Reincluded);
    }
    if tracked(&repo).map_err(unreadable)? {
        return Err(Unprotected::Tracked);
    }
    if let Some(found) = in_history(&repo).map_err(|e| unread_history(&repo, e))? {
        return Err(found);
    }
    if let Some(addition) = addition {
        append(&exclude, &addition)?;
    }
    if guard == Guard::Missing {
        make_guard(&thoughts)?;
        keep_searchable(&thoughts);
    }
    let around = around?;
    for (exclude, rule) in &around {
        let rules = read_rules(exclude)?;
        if !holds(&rules, rule) {
            append(exclude, &rule_after(&rules, rule))?;
        }
    }
    match around.is_empty() {
        true => Ok(()),
        false => Err(Unprotected::InsideAnother),
    }
}

// WHY: `git worktree remove` takes the guard and leaves the junctions, and then the checkouts around them
// reach the notes. `archived-contexts/` is excluded there as a whole.
fn checkouts_around(repo: &Repository, checkout: &Path) -> Checked<Vec<(PathBuf, String)>> {
    if !repo.is_worktree() {
        return Ok(Vec::new());
    }
    let checkout = dunce::canonicalize(checkout).map_err(unreadable)?;
    let mut around = Vec::new();
    for folder in checkout.ancestors().skip(1) {
        let Some(outer) = repository_at(folder)? else {
            continue;
        };
        let Some(top) = outer.workdir() else {
            continue;
        };
        let top = dunce::canonicalize(top).map_err(unreadable)?;
        let Ok(inside) = checkout.strip_prefix(&top) else {
            continue;
        };
        let folders: String = inside
            .iter()
            .map(|folder| escaped(&folder.to_string_lossy()) + "/")
            .collect();
        let rule = format!("/{folders}{THOUGHTS_DIR}/");
        let exclude = exclude_of(&outer);
        if !(rule.starts_with(ARCHIVED) && holds(&read_rules(&exclude)?, ARCHIVED)) {
            around.push((exclude, rule));
        }
        if !outer.is_worktree() {
            break;
        }
    }
    Ok(around)
}

// WHY: libgit2 also answers "not found" for a `.git` that leads nowhere.
fn repository_at(folder: &Path) -> Checked<Option<Repository>> {
    match Repository::open(folder) {
        Ok(repo) => Ok(Some(repo)),
        Err(e) if e.code() == git2::ErrorCode::NotFound => {
            match folder.join(".git").try_exists().map_err(unreadable)? {
                true => Err(unreadable(e)),
                false => Ok(None),
            }
        }
        Err(e) => Err(unreadable(e)),
    }
}

fn escaped(folder: &str) -> String {
    ['\\', '[', '*', '?']
        .iter()
        .fold(folder.to_string(), |name, c| {
            name.replace(*c, &format!("\\{c}"))
        })
}

fn exclude_of(repo: &Repository) -> PathBuf {
    crate::gitops::common_dir(repo).join("info").join("exclude")
}

fn holds(rules: &str, rule: &str) -> bool {
    rules.lines().any(|line| line.trim() == rule)
}

pub(super) fn excluded(checkout: &Path) -> bool {
    Repository::open(checkout).is_ok_and(|repo| {
        read_rules(&exclude_of(&repo)).is_ok_and(|rules| holds(&rules, OUTER_RULE))
    })
}

// WHY: `/thoughts/` is excluded, and git overwrites an ignored file without asking.
pub(super) fn allow(checkout: &Path, rev: &str) -> Checked<()> {
    if junctions(checkout).is_empty() {
        return Ok(());
    }
    let repo = Repository::open(checkout).map_err(unreadable)?;
    let remotes = repo.remotes().map_err(unreadable)?;
    let tracking = remotes.iter().flatten().map(|name| format!("{name}/{rev}"));
    let tip = std::iter::once(rev.to_string())
        .chain(tracking)
        .find_map(|name| repo.revparse_single(&name).ok()?.peel_to_commit().ok());
    match tip {
        Some(tip) if holds_notes(&tip).map_err(unreadable)? => Err(Unprotected::Branch {
            branch: rev.trim_prefix("refs/remotes/").to_string(),
        }),
        _ => Ok(()),
    }
}

pub(crate) fn is_guard_lock(lock: &Path) -> bool {
    std::fs::read_to_string(lock).is_ok_and(|text| text == LOCK_TEXT)
}

fn safe_git(version: Option<[u64; 3]>) -> Checked<()> {
    match version {
        Some(version) if version >= SAFE_GIT => Ok(()),
        found => Err(Unprotected::GitTooOld {
            found: found.map_or("of an unknown version".into(), |v| {
                v.map(|part| part.to_string()).join(".")
            }),
        }),
    }
}

#[derive(PartialEq)]
enum Guard {
    Missing,
    Ours,
}

impl Guard {
    fn of(thoughts: &Path, notes: &Path) -> Checked<Self> {
        if !real_folder(thoughts).map_err(unreadable)? {
            return Err(Unprotected::NotAFolder);
        }
        let full = |path: &Path| std::fs::canonicalize(path).ok();
        if full(notes)
            .zip(full(thoughts))
            .is_some_and(|(n, t)| n.starts_with(t))
        {
            return Err(Unprotected::OwnRepo);
        }
        let dot_git = thoughts.join(".git");
        match real_folder(&dot_git) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Guard::Missing),
            Err(e) => Err(unreadable(e)),
            Ok(true) if is_ours(thoughts, &dot_git) => Ok(Guard::Ours),
            Ok(true) if is_half_made(&dot_git) => Ok(Guard::Missing),
            Ok(_) => Err(Unprotected::OwnRepo),
        }
    }
}

fn is_ours(thoughts: &Path, dot_git: &Path) -> bool {
    let empty = Repository::open(thoughts).is_ok_and(|repo| {
        repo.references()
            .is_ok_and(|mut refs| refs.next().is_none())
            && repo
                .head()
                .is_err_and(|e| e.code() == git2::ErrorCode::UnbornBranch)
    });
    let rules = read_rules(&dot_git.join("info").join("exclude")).unwrap_or_default();
    let in_force = |line: &&str| !line.is_empty() && !line.starts_with('#');
    empty
        && rules
            .lines()
            .map(str::trim)
            .filter(in_force)
            .eq([INNER_RULE])
}

fn is_half_made(dot_git: &Path) -> bool {
    let holds_objects = walkdir::WalkDir::new(dot_git.join("objects"))
        .into_iter()
        .flatten()
        .any(|entry| entry.file_type().is_file());
    !holds_objects && !dot_git.join("index").exists()
}

fn make_guard(thoughts: &Path) -> Checked<()> {
    // WHY: while the handle is open nothing can swap the folder for a link to the real notes.
    let _held = super::manager::hold(thoughts).map_err(unreadable)?;
    let dot_git = thoughts.join(".git");
    let mut options = RepositoryInitOptions::new();
    options.external_template(false);
    Repository::init_opts(thoughts, &options)
        .map_err(|e| unwritable(&dot_git)(std::io::Error::other(e)))?;
    let exclude = dot_git.join("info").join("exclude");
    let rules = read_rules(&exclude)?;
    let last = rules
        .lines()
        .map(str::trim)
        .rfind(|line| *line == INNER_RULE || line.starts_with('!'));
    if last != Some(INNER_RULE) {
        append(&exclude, &rule_after(&rules, INNER_RULE))?;
    }
    lock(thoughts)
}

fn lock(thoughts: &Path) -> Checked<()> {
    let lock = thoughts.join(".git").join(LOCK_FILE);
    write_once(&lock, LOCK_TEXT).map_err(unwritable(&lock))
}

// WHY: ripgrep reads the guard's `*` too, and an `.ignore` is what outranks it.
fn keep_searchable(thoughts: &Path) {
    let searchable = thoughts.join("searchable");
    if real_folder(&searchable).unwrap_or(false)
        && let Err(e) = write_once(&searchable.join(".ignore"), "!*\n")
    {
        tracing::warn!("ripgrep can't search {}: {e}", searchable.display());
    }
}

fn write_once(path: &Path, content: &str) -> std::io::Result<()> {
    match std::fs::File::create_new(path) {
        Ok(mut file) => file.write_all(content.as_bytes()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

fn read_rules(path: &Path) -> Checked<String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(unreadable(format!("{}: {e}", path.display()))),
    }
}

fn rule_after(rules: &str, rule: &str) -> String {
    let end = if rules.contains("\r\n") { "\r\n" } else { "\n" };
    let open = !rules.is_empty() && !rules.ends_with('\n');
    format!("{}{rule}{end}", if open { end } else { "" })
}

fn append(path: &Path, addition: &str) -> Checked<()> {
    path.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
        })
        .and_then(|mut file| file.write_all(addition.as_bytes()))
        .map_err(unwritable(path))
}

// WHY: git reads `.gitignore` after `info/exclude`, and rules added here outrank both files.
fn reincluded(repo: &Repository, rules: &str) -> Result<bool, git2::Error> {
    repo.clear_ignore_rules()?;
    repo.add_ignore_rule(rules)?;
    repo.is_path_ignored("thoughts/").map(|ignored| !ignored)
}

fn is_thoughts(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(THOUGHTS_DIR.as_bytes())
}

fn tracked(repo: &Repository) -> Result<bool, git2::Error> {
    let top = |path: &[u8]| path.split(|b| *b == b'/').next().is_some_and(is_thoughts);
    Ok(repo.index()?.iter().any(|entry| top(&entry.path)))
}

fn holds_notes(commit: &Commit<'_>) -> Result<bool, git2::Error> {
    Ok(commit
        .tree()?
        .iter()
        .any(|entry| is_thoughts(entry.name_bytes())))
}

fn unread_history(repo: &Repository, e: git2::Error) -> Unprotected {
    let promised = repo.config().and_then(|config| {
        let mut found = false;
        config
            .entries(Some(r"^remote\..*\.promisor$"))?
            .for_each(|_| found = true)?;
        Ok(found)
    });
    match e.code() == git2::ErrorCode::NotFound && promised.unwrap_or(false) {
        true => Unprotected::PartialClone,
        false => unreadable(e),
    }
}

// WHY: only a clean check is recorded, so without this a repo with such a commit is read in full each time.
static HOLDERS: Mutex<BTreeMap<PathBuf, (String, Oid)>> = Mutex::new(BTreeMap::new());

fn holders() -> MutexGuard<'static, BTreeMap<PathBuf, (String, Oid)>> {
    HOLDERS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn read_history(checkout: &Path) {
    if !junctions(checkout).is_empty()
        && let Ok(repo) = Repository::open(checkout)
        && let Err(e) = in_history(&repo)
    {
        tracing::debug!("the history of {} wasn't read: {e}", checkout.display());
    }
}

fn in_history(repo: &Repository) -> Result<Option<Unprotected>, git2::Error> {
    let common = crate::gitops::common_dir(repo);
    let key = std::fs::canonicalize(&common).unwrap_or_else(|_| common.clone());
    let refs = refs(repo)?;
    let still =
        |(branch, commit): &(String, Oid)| match refs.iter().find(|(name, _)| name == branch) {
            Some((_, at)) => reaches(repo, branch, *at, *commit),
            None => Ok(None),
        };
    let known = holders().get(&key).cloned();
    if let Some(holder) = known
        && let Some(found) = still(&holder)?
    {
        return Ok(Some(found));
    }

    // WHY: deepening a shallow clone adds older commits below tips that were already read.
    let record = (!repo.is_shallow()).then(|| common.join(RECORD));
    let clean = record.as_deref().map(clean_tips).unwrap_or_default();
    let mut new = Vec::new();
    for (name, at) in refs.iter().filter(|(_, at)| !clean.contains(at)) {
        if let Ok(tip) = repo.find_object(*at, None)?.peel_to_commit() {
            new.push((name, tip));
        }
    }
    if let Some(holder) = first_holder(repo, &new, &clean)? {
        let found = still(&holder);
        holders().insert(key, holder);
        return found;
    }
    holders().remove(&key);
    let tips: BTreeSet<Oid> = refs.iter().map(|(_, at)| *at).collect();
    if let Some(record) = record.filter(|_| tips != clean)
        && let Err(e) = write_clean_tips(&record, &tips)
    {
        tracing::debug!("{} wasn't written: {e}", record.display());
    }
    Ok(None)
}

fn clean_tips(record: &Path) -> BTreeSet<Oid> {
    let whole = |line: &str| {
        (line.len() == 40)
            .then(|| Oid::from_str(line).ok())
            .flatten()
    };
    std::fs::read_to_string(record)
        .ok()
        .and_then(|text| text.lines().map(whole).collect())
        .unwrap_or_default()
}

fn write_clean_tips(record: &Path, tips: &BTreeSet<Oid>) -> std::io::Result<()> {
    let partial = record.with_extension(std::process::id().to_string());
    std::fs::write(
        &partial,
        tips.iter()
            .map(|tip| format!("{tip}\n"))
            .collect::<String>(),
    )?;
    std::fs::rename(&partial, record)
}

fn first_holder(
    repo: &Repository,
    new: &[(&String, Commit<'_>)],
    clean: &BTreeSet<Oid>,
) -> Result<Option<(String, Oid)>, git2::Error> {
    for (name, tip) in new {
        if holds_notes(tip)? {
            return Ok(Some((name.to_string(), tip.id())));
        }
    }
    let mut walk = repo.revwalk()?;
    for (_, tip) in new {
        walk.push(tip.id())?;
    }
    for at in clean {
        let _ = walk.hide(*at);
    }
    for commit in walk {
        let commit = commit?;
        if holds_notes(&repo.find_commit(commit)?)? {
            for (name, tip) in new {
                if repo.graph_descendant_of(tip.id(), commit)? {
                    return Ok(Some((name.to_string(), commit)));
                }
            }
        }
    }
    Ok(None)
}

fn reaches(
    repo: &Repository,
    branch: &str,
    at: Oid,
    commit: Oid,
) -> Result<Option<Unprotected>, git2::Error> {
    let Ok(tip) = repo.find_object(at, None)?.peel_to_commit() else {
        return Ok(None);
    };
    let branch = branch.to_string();
    Ok(if holds_notes(&tip)? {
        Some(Unprotected::Branch { branch })
    } else if repo.graph_descendant_of(tip.id(), commit)? {
        Some(Unprotected::History { branch })
    } else {
        None
    })
}

fn refs(repo: &Repository) -> Result<Vec<(String, Oid)>, git2::Error> {
    let detached = repo
        .head()
        .ok()
        .filter(|head| !head.is_branch())
        .and_then(|head| head.target())
        .map(|at| ("HEAD".to_string(), at));
    Ok(repo
        .references()?
        .flatten()
        .filter_map(|r| {
            Some((
                String::from_utf8_lossy(r.shorthand_bytes()).into(),
                r.target()?,
            ))
        })
        .chain(detached)
        .collect())
}
