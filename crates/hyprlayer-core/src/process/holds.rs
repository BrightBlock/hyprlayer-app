use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::time::Instant;

// WHY: longer than a Setup's 600 s run waited on by one more server's, so a run gives up only on a
// stopped server that hangs.
const OLDER_RUN_WAIT: Duration = Duration::from_secs(30 * 60);
const POLL: Duration = Duration::from_millis(100);

struct Server {
    dir: PathBuf,
    name: String,
}

static SERVER: OnceLock<Server> = OnceLock::new();
type Held = HashMap<PathBuf, (std::fs::File, usize)>;
static HELD: Mutex<Option<Held>> = Mutex::new(None);

// WHY: a server's runs in one repo share one lock file named for the server's start, so the next
// server can see that an older one, stopped or not, still runs something there.
pub fn repo_holds(dir: PathBuf) {
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = format!("{started:032}-{:010}.lock", std::process::id());
    let _ = SERVER.set(Server { dir, name });
}

// WHY: a project's worktrees share one git dir, so a run in any of them can trip over another's
// locks; keying by that common dir covers them all.
fn common_dir(repo: &Path) -> PathBuf {
    let path = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    path.ancestors()
        .find_map(|dir| {
            let dot = dir.join(".git");
            match dot.is_dir() {
                true => Some(dot),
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

pub(super) struct RepoHold(PathBuf);

pub(super) fn hold(repo: &Path) -> Option<RepoHold> {
    let server = SERVER.get()?;
    let dir = server.dir.join(key(repo));
    std::fs::create_dir_all(&dir).ok()?;
    let lock = dir.join(&server.name);
    let mut held = HELD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let held = held.get_or_insert_with(HashMap::new);
    match held.get_mut(&lock) {
        Some((_, count)) => *count += 1,
        None => {
            let file = open(&lock).ok()?;
            let _ = file.lock();
            held.insert(lock.clone(), (file, 1));
        }
    }
    Some(RepoHold(lock))
}

impl Drop for RepoHold {
    fn drop(&mut self) {
        let mut held = HELD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(held) = held.as_mut() else { return };
        let last = held.get_mut(&self.0).is_some_and(|(_, count)| {
            *count -= 1;
            *count == 0
        });
        if last {
            held.remove(&self.0);
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

fn older_holds(hold: &RepoHold) -> bool {
    let (Some(dir), Some(own)) = (hold.0.parent(), hold.0.file_name()) else {
        return false;
    };
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().as_os_str() < own)
        .any(|entry| {
            open(&entry.path())
                .is_ok_and(|file| matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)))
        })
}

// WHY: a stopped server's git or Setup may still be writing this repo; a run started beside it
// would trip over its `index.lock`, or leave it tripping over ours.
pub(super) async fn outwait_older(hold: &RepoHold, program: &str) {
    let deadline = Instant::now() + OLDER_RUN_WAIT;
    let waited = Instant::now();
    let mut logged = false;
    while older_holds(hold) {
        if Instant::now() >= deadline {
            tracing::warn!("`{program}` stopped waiting for an older server's runs in its repo");
            return;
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

// WHY: work that reads a repo's state before its runs (a sync's rebase recovery) must see it only
// once no older server writes there.
pub async fn repo_turn(repo: &Path, what: &str) -> RepoTurn {
    let hold = hold(repo);
    if let Some(hold) = &hold {
        outwait_older(hold, what).await;
    }
    RepoTurn { _hold: hold }
}
