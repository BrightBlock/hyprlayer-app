use crate::cmd::have;
use crate::config::env;
use crate::volumes::docker;
use anyhow::{Context, Result, bail};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

const DOCKER_SOCKET: &str = "unix:///var/run/docker.sock";
const BUILDERS: [&str; 3] = ["cargo", "cargo-nextest", "rustc"];

struct Process {
    pid: u32,
    parent: u32,
    command: String,
    files: Vec<String>,
}

pub struct Processes {
    all: Vec<Process>,
    asking: HashSet<u32>,
    mounts: Vec<PathBuf>,
}

impl Processes {
    pub fn now() -> Result<Self> {
        let me = std::process::id();
        let exe = std::fs::canonicalize(std::env::current_exe()?)?;
        let mut files = open_files()?;
        // WHY: an empty or partial answer would read as "nobody uses it", so the check must at least see this process.
        if !files
            .get(&me)
            .is_some_and(|f| f.iter().any(|p| Path::new(p) == exe))
        {
            bail!("the process check did not see this process, so nothing is removed");
        }
        // WHY: this process holds the locks of the build it asks about.
        files.insert(me, vec![exe.to_string_lossy().into_owned()]);
        let all: Vec<Process> = commands()?
            .into_iter()
            .map(|(pid, parent, command)| Process {
                pid,
                parent,
                command,
                files: files.remove(&pid).unwrap_or_default(),
            })
            .collect();
        let parents: HashMap<u32, u32> = all.iter().map(|p| (p.pid, p.parent)).collect();
        let asking = std::iter::successors(Some(me), |pid| {
            parents.get(pid).copied().filter(|parent| *parent > 1)
        })
        .take(64)
        .collect();
        Ok(Self {
            all,
            asking,
            mounts: container_mounts()
                .context("could not learn what containers use, so no build goes")?,
        })
    }

    pub fn user_of(&self, dir: &Path, checkout: Option<&Path>) -> Option<String> {
        let dir_text = dir.to_string_lossy();
        // WHY: macOS resolves /tmp and /var to /private, which a typed command line leaves out.
        let spellings = [
            Some(dir_text.as_ref()),
            dir_text.strip_prefix("/private").filter(|p| !p.is_empty()),
        ];
        let named = |command: &str| spellings.iter().flatten().any(|dir| names(command, dir));
        let has = |p: &Process, dir: &Path| p.files.iter().any(|f| Path::new(f).starts_with(dir));
        // WHY: between two tests nextest has no file of the build open, only its own program and the checkout.
        let builds_here = |p: &Process| {
            checkout.is_some_and(|c| has(p, c))
                && p.files.iter().any(|f| {
                    Path::new(f)
                        .file_name()
                        .is_some_and(|name| BUILDERS.iter().any(|b| name == *b))
                })
        };
        self.all
            .iter()
            .find(|p| {
                has(p, dir)
                    || (!self.asking.contains(&p.pid) && (named(&p.command) || builds_here(p)))
            })
            .map(|p| {
                let command: String = p.command.chars().take(100).collect();
                format!("in use by pid {} ({command})", p.pid)
            })
            .or_else(|| {
                self.mounts
                    .iter()
                    .find(|m| {
                        m.starts_with(dir)
                            || dir.starts_with(m)
                            || checkout.is_some_and(|c| m.starts_with(c))
                    })
                    .map(|m| format!("a running container mounts {}", m.display()))
            })
    }
}

fn names(command: &str, dir: &str) -> bool {
    command.match_indices(dir).any(|(at, found)| {
        command[at + found.len()..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_alphanumeric() || "-_.".contains(c)))
    })
}

fn container_mounts() -> Result<Vec<PathBuf>> {
    let known = [Some(DOCKER_SOCKET.to_string()), env("DOCKER_HOST")];
    let contexts = match have("docker") {
        true => ask_docker(&["context", "ls", "--format", "{{.DockerEndpoint}}"])?,
        false => String::new(),
    };
    known
        .into_iter()
        .flatten()
        .chain(contexts.lines().map(str::to_string))
        .filter(|host| host.starts_with("unix://"))
        .collect::<BTreeSet<_>>()
        .iter()
        .filter_map(|host| match listens(host) {
            Ok(false) => None,
            Ok(true) => Some(mounts_at(host)),
            Err(e) => Some(Err(e)),
        })
        .collect::<Result<Vec<_>>>()
        .map(|mounts| mounts.concat())
}

fn ask_docker(args: &[&str]) -> Result<String> {
    let out = docker(args, 20)?;
    match out.status.success() {
        true => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        false => bail!("{}", String::from_utf8_lossy(&out.stderr).trim()),
    }
}

// WHY: only a dead socket proves that a daemon runs no container; docker's own error reads the same for a busy one.
#[cfg(unix)]
fn listens(host: &str) -> Result<bool> {
    use std::io::ErrorKind::{ConnectionRefused, NotFound};
    match std::os::unix::net::UnixStream::connect(host.trim_start_matches("unix://")) {
        Ok(_) => Ok(true),
        Err(e) if [ConnectionRefused, NotFound].contains(&e.kind()) => Ok(false),
        Err(e) => Err(e).with_context(|| format!("asking {host}")),
    }
}

#[cfg(not(unix))]
fn listens(_: &str) -> Result<bool> {
    Ok(false)
}

fn mounts_at(host: &str) -> Result<Vec<PathBuf>> {
    let sources = || -> Result<String> {
        let ids = ask_docker(&["--host", host, "ps", "--quiet"])?;
        let ids: Vec<&str> = ids.split_whitespace().collect();
        let format = "{{range .Mounts}}{{println .Source}}{{end}}";
        match ids.is_empty() {
            true => Ok(ids.concat()),
            false => ask_docker(
                &[
                    &["--host", host, "container", "inspect", "--format", format],
                    &ids[..],
                ]
                .concat(),
            ),
        }
    };
    // WHY: a container that ends between the two questions fails the second one, so it gets one more try.
    let sources = sources().or_else(|_| sources())?;
    Ok(sources
        .lines()
        .filter(|l| !l.is_empty())
        .flat_map(spellings)
        .collect())
}

fn spellings(source: &str) -> Vec<PathBuf> {
    // WHY: Docker Desktop names this machine's folders below /host_mnt.
    let source = Path::new(source.strip_prefix("/host_mnt").unwrap_or(source));
    std::fs::canonicalize(source)
        .into_iter()
        .chain([source.to_path_buf()])
        .collect()
}

#[cfg(unix)]
fn commands() -> Result<Vec<(u32, u32, String)>> {
    Ok(crate::cmd::Cmd::new("ps")
        .args(["-axww", "-o", "pid=,ppid=,command="])
        .read()?
        .lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim_start().split_once(' ')?;
            let (parent, command) = rest.trim_start().split_once(' ')?;
            Some((
                pid.parse().ok()?,
                parent.parse().ok()?,
                command.trim().to_string(),
            ))
        })
        .collect())
}

#[cfg(target_os = "macos")]
fn open_files() -> Result<HashMap<u32, Vec<String>>> {
    let out = crate::cmd::Cmd::new("/usr/sbin/lsof")
        .args(["-w", "-n", "-P", "-F", "pn"])
        .timeout(60)
        .output()?;
    let mut files: HashMap<u32, Vec<String>> = HashMap::new();
    let mut pid = 0;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        match (line.strip_prefix('p'), line.strip_prefix('n')) {
            (Some(p), _) => pid = p.parse().unwrap_or(0),
            (_, Some(name)) => files.entry(pid).or_default().push(name.to_string()),
            _ => {}
        }
    }
    Ok(files)
}

#[cfg(target_os = "linux")]
fn open_files() -> Result<HashMap<u32, Vec<String>>> {
    let text = |path: PathBuf| {
        std::fs::read_link(path)
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    };
    Ok(std::fs::read_dir("/proc")?
        .filter_map(|e| e.ok())
        .filter_map(|e| Some((e.file_name().to_str()?.parse().ok()?, e.path())))
        .map(|(pid, proc): (u32, PathBuf)| {
            let maps = std::fs::read_to_string(proc.join("maps")).unwrap_or_default();
            let mapped = maps
                .lines()
                .filter_map(|l| l.find('/').map(|at| l[at..].to_string()));
            let open = std::fs::read_dir(proc.join("fd"))
                .into_iter()
                .flatten()
                .filter_map(|fd| text(fd.ok()?.path()));
            let files = ["exe", "cwd"]
                .iter()
                .filter_map(|link| text(proc.join(link)))
                .chain(open)
                .chain(mapped)
                .collect();
            (pid, files)
        })
        .collect())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn open_files() -> Result<HashMap<u32, Vec<String>>> {
    bail!(
        "only macOS and Linux have a process check here; prune-e2e.ps1 cleans the Windows test host"
    )
}

#[cfg(not(unix))]
fn commands() -> Result<Vec<(u32, u32, String)>> {
    bail!(
        "only macOS and Linux have a process check here; prune-e2e.ps1 cleans the Windows test host"
    )
}
