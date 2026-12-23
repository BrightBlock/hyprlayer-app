use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use tokio::time::Instant;

// WHY: longer than a Setup's 600 s run waited on by one more server's, so a run gives up only on a
// stopped server that hangs.
const OLDER_RUN_WAIT: Duration = Duration::from_secs(30 * 60);
const POLL: Duration = Duration::from_millis(100);
// WHY: a holder creates and locks its file at once, so an unlocked one this old belongs to a server
// that died.
const DEAD_AFTER: Duration = Duration::from_secs(60);

struct Server {
    dir: PathBuf,
    name: String,
}

static SERVER: OnceLock<Server> = OnceLock::new();
type Held = HashMap<PathBuf, (std::fs::File, usize)>;
static HELD: Mutex<Option<Held>> = Mutex::new(None);
static WAITED: Mutex<Option<HashMap<PathBuf, (Instant, bool)>>> = Mutex::new(None);

// WHY: a server's runs in one repo share one lock file named for the server's place in a start
// sequence, so the next server can see that an older one, stopped or not, still runs something there.
// A counter, not the clock, which can step back between two starts.
pub fn repo_holds(dir: PathBuf) {
    let seq = next_start(&dir).unwrap_or_else(|e| {
        tracing::warn!("no start sequence in {}: {e}", dir.display());
        highest_held(&dir).saturating_add(1)
    });
    let name = format!("{seq:020}-{:010}.lock", std::process::id());
    let _ = SERVER.set(Server { dir, name });
}

// WHY: rewritten whole through a rename, and never below a seq a lock file names, so a torn or
// emptied counter cannot hand out a seq older than a live server's.
fn next_start(dir: &Path) -> std::io::Result<u64> {
    std::fs::create_dir_all(dir)?;
    let turn = open(&dir.join("starts.lock"))?;
    turn.lock()?;
    let counted = std::fs::read_to_string(dir.join("starts"))
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let next = counted.max(highest_held(dir)).saturating_add(1);
    let staged = dir.join("starts.tmp");
    std::fs::write(&staged, next.to_string())?;
    std::fs::rename(&staged, dir.join("starts"))?;
    Ok(next)
}

fn highest_held(dir: &Path) -> u64 {
    let entries = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries(dir)
        .filter(|entry| entry.path().is_dir())
        .flat_map(|repo| entries(&repo.path()))
        .filter_map(|lock| {
            lock.file_name()
                .to_str()?
                .split_once('-')?
                .0
                .parse::<u64>()
                .ok()
        })
        .max()
        .unwrap_or(0)
}

// WHY: a project's worktrees share one git dir, so a run in any of them can trip over another's
// locks; keying by that common dir covers them all.
fn common_dir(repo: &Path) -> PathBuf {
    let path = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    path.ancestors()
        .find_map(|dir| {
            let dot = dir.join(".git");
            match dot.is_dir() {
                true => Some(std::fs::canonicalize(&dot).unwrap_or(dot)),
                false => std::fs::read_to_string(&dot).ok().and_then(|link| {
                    let git_dir = dir.join(link.trim().strip_prefix("gitdir:")?.trim());
                    let common = std::fs::read_to_string(git_dir.join("commondir"))
                        .map(|common| git_dir.join(common.trim()))
                        .unwrap_or(git_dir);
                    Some(std::fs::canonicalize(&common).unwrap_or(common))
                }),
            }
        })
        .unwrap_or(path)
}

// WHY: a stable hash, so servers built by different toolchains name a repo alike.
fn key(repo: &Path) -> String {
    let hash = common_dir(repo)
        .to_string_lossy()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("{hash:016x}")
}

fn open(lock: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock)
}

pub(super) struct RepoHold {
    lock: PathBuf,
}

pub(super) fn hold(repo: &Path) -> Option<RepoHold> {
    let server = SERVER.get()?;
    let dir = server.dir.join(key(repo));
    std::fs::create_dir_all(&dir).ok()?;
    let lock = dir.join(&server.name);
    let mut held = HELD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let held = held.get_or_insert_with(HashMap::new);
    let (file, count) = match held.remove(&lock) {
        Some((file, count)) => (file, count + 1),
        None => {
            let file = open(&lock).ok()?;
            let _ = file.lock();
            (file, 1)
        }
    };
    held.insert(lock.clone(), (file, count));
    Some(RepoHold { lock })
}

impl Drop for RepoHold {
    fn drop(&mut self) {
        let mut held = HELD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(held) = held.as_mut() else { return };
        let last = held.get_mut(&self.lock).is_some_and(|(_, count)| {
            *count -= 1;
            *count == 0
        });
        if last {
            held.remove(&self.lock);
            let _ = std::fs::remove_file(&self.lock);
        }
    }
}

fn dead(lock: &Path) -> bool {
    std::fs::metadata(lock)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| SystemTime::now().duration_since(at).ok())
        .is_some_and(|age| age > DEAD_AFTER)
}

// WHY: each older holder gets one wait budget per server, so a hung one costs it once, not once per run.
fn older_holds(hold: &RepoHold) -> Vec<PathBuf> {
    let (Some(dir), Some(own)) = (hold.lock.parent(), hold.lock.file_name()) else {
        return Vec::new();
    };
    let held: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().as_os_str() < own)
        .map(|entry| entry.path())
        .filter(|lock| match open(lock).map(|file| file.try_lock()) {
            Ok(Err(std::fs::TryLockError::WouldBlock)) => true,
            Ok(Ok(())) if dead(lock) => {
                let _ = std::fs::remove_file(lock);
                false
            }
            _ => false,
        })
        .collect();
    let mut waited = WAITED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let waited = waited.get_or_insert_with(HashMap::new);
    let now = Instant::now();
    held.into_iter()
        .filter(|lock| {
            let (since, gave_up) = waited.entry(lock.clone()).or_insert((now, false));
            let waits = now < *since + OLDER_RUN_WAIT;
            if !waits && !*gave_up {
                tracing::warn!(
                    "stopped waiting for an older server's runs in {}",
                    lock.display()
                );
                *gave_up = true;
            }
            waits
        })
        .collect()
}

// WHY: a stopped server's git or Setup may still be writing this repo; a run started beside it
// would trip over its `index.lock`, or leave it tripping over ours.
pub(super) async fn outwait_older(hold: &RepoHold, program: &str) {
    let waited = Instant::now();
    let mut logged = false;
    loop {
        let older = older_holds(hold);
        if older.is_empty() {
            break;
        }
        if !logged {
            tracing::info!("`{program}` waits for an older server's runs in its repo");
            logged = true;
        }
        tokio::time::sleep(POLL).await;
    }
    if logged {
        tracing::info!(
            "`{program}` starts after waiting {:?} for an older server's runs",
            waited.elapsed()
        );
    }
}

pub struct RepoTurn {
    _hold: Option<RepoHold>,
}

// WHY: work that reads a repo's state before its runs (a sync's unsettled check) must see it only
// once no older server writes there.
pub async fn repo_turn(repo: &Path, what: &str) -> RepoTurn {
    let hold = hold(repo);
    if let Some(hold) = &hold {
        outwait_older(hold, what).await;
    }
    RepoTurn { _hold: hold }
}
