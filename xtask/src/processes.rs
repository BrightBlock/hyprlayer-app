use crate::cmd::{Cmd, have};
use anyhow::{Context, Result, bail};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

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
            mounts: container_mounts()?,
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
        self.all
            .iter()
            .find(|p| {
                p.files.iter().any(|f| Path::new(f).starts_with(dir))
                    || (!self.asking.contains(&p.pid) && named(&p.command))
            })
            .map(|p| {
                let command: String = p.command.chars().take(100).collect();
                format!("in use by pid {} ({command})", p.pid)
            })
            .or_else(|| {
                self.mounts
                    .iter()
                    .find(|m| m.starts_with(dir) || checkout.is_some_and(|c| m.starts_with(c)))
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
    if !have("docker") {
        return Ok(Vec::new());
    }
    // WHY: DOCKER_HOST may name another machine, whose containers cannot mount a folder of this one.
    let docker = |args: &[&str]| {
        Cmd::new("docker")
            .args(args)
            .env_remove("DOCKER_HOST")
            .timeout(20)
            .output()
    };
    let listed = docker(&["ps", "--quiet"]).context("could not ask Docker what it runs")?;
    let ids = String::from_utf8_lossy(&listed.stdout).into_owned();
    let ids: Vec<&str> = ids.split_whitespace().collect();
    if String::from_utf8_lossy(&listed.stderr).contains("permission denied") {
        bail!("could not ask Docker what it runs: permission denied");
    }
    // WHY: a daemon that is not running runs no container, and that is how this fails then.
    if !listed.status.success() || ids.is_empty() {
        return Ok(Vec::new());
    }
    let format = "{{range .Mounts}}{{println .Source}}{{end}}";
    let mounts = docker(&[&["inspect", "--format", format], &ids[..]].concat())
        .context("could not ask Docker what its containers mount")?;
    Ok(String::from_utf8_lossy(&mounts.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect())
}

#[cfg(unix)]
fn commands() -> Result<Vec<(u32, u32, String)>> {
    Ok(Cmd::new("ps")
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
    let out = Cmd::new("/usr/sbin/lsof")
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
