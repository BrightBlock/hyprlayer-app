#[cfg(unix)] // windows: each sandbox's kill-on-close job ends its servers, and e2e.ps1 removes the run's temp folder
mod keeper {
    use std::os::unix::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const HOLD: &str = "hold";
    const GRACE: Duration = Duration::from_secs(10);

    #[derive(Clone)]
    struct Process {
        pid: i32,
        parent: i32,
        started: String,
    }

    impl Process {
        fn is(&self, other: &Self) -> bool {
            self.pid == other.pid && self.started == other.started
        }

        fn alive(&self, table: &[Self]) -> bool {
            table.iter().any(|p| p.is(self))
        }
    }

    #[derive(Default)]
    struct Started {
        folder: Option<PathBuf>,
        servers: Vec<Process>,
        containers: Vec<String>,
    }

    pub fn run() {
        match std::env::args().nth(1).as_deref() {
            Some(HOLD) => hold(),
            _ => detach(),
        }
    }

    // WHY: whatever kills a test may kill its process group or its whole tree, so the keeper leads a group of its own
    // and, once this parent exits, is no longer the test's descendant. This parent exits at once, so init reaps it.
    #[allow(clippy::zombie_processes)]
    fn detach() {
        let me = std::env::current_exe().expect("locate the keeper");
        Command::new(me)
            .arg(HOLD)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("start the keeper");
    }

    fn hold() {
        [libc::SIGHUP, libc::SIGINT, libc::SIGTERM]
            .into_iter()
            .for_each(|signal| {
                // SAFETY: ignoring a signal takes no pointers.
                unsafe { libc::signal(signal, libc::SIG_IGN) };
            });
        let mut started = Started::default();
        for line in std::io::stdin().lines().map_while(Result::ok) {
            match line.split_once(' ') {
                Some(("folder", path)) => started.folder = Some(PathBuf::from(path)),
                Some(("container", name)) => started.containers.push(name.to_string()),
                Some(("server", pid)) => started
                    .servers
                    .extend(table().into_iter().find(|p| p.pid.to_string() == pid)),
                _ if line == "done" => return,
                _ => {}
            }
        }
        started.end();
    }

    impl Started {
        fn end(self) {
            let running = table();
            let servers: Vec<Process> = self
                .servers
                .into_iter()
                .filter(|s| s.alive(&running))
                .collect();
            let tree = with_descendants(&servers, &running);
            servers.iter().for_each(|s| signal(s, libc::SIGTERM));
            let deadline = Instant::now() + GRACE;
            while servers.iter().any(|s| s.alive(&table())) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
            let left = table();
            tree.iter()
                .filter(|p| p.alive(&left))
                .for_each(|p| signal(p, libc::SIGKILL));
            self.containers.iter().for_each(|name| {
                let _ = Command::new("docker")
                    .args(["rm", "--force", name])
                    .stdin(Stdio::null())
                    .status();
            });
            if let Some(folder) = self.folder {
                let _ = (0..5).try_for_each(|_| match std::fs::remove_dir_all(&folder) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        std::thread::sleep(Duration::from_millis(200));
                        Ok(())
                    }
                    _ => Err(()),
                });
            }
        }
    }

    fn with_descendants(roots: &[Process], table: &[Process]) -> Vec<Process> {
        let mut tree = roots.to_vec();
        let mut next = 0;
        while let Some(parent) = tree.get(next).map(|p| p.pid) {
            tree.extend(table.iter().filter(|p| p.parent == parent).cloned());
            next += 1;
        }
        tree
    }

    fn signal(process: &Process, signal: i32) {
        // SAFETY: kill(2) takes no pointers, and the pid was just matched with its start time.
        unsafe { libc::kill(process.pid, signal) };
    }

    fn table() -> Vec<Process> {
        let listed = Command::new("ps")
            .args(["-axo", "pid=,ppid=,lstart="])
            .stdin(Stdio::null())
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default();
        listed
            .lines()
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                Some(Process {
                    pid: words.next()?.parse().ok()?,
                    parent: words.next()?.parse().ok()?,
                    started: words.collect::<Vec<_>>().join(" "),
                })
            })
            .collect()
    }
}

fn main() {
    #[cfg(unix)] // windows: as above, nothing to keep
    keeper::run();
}
