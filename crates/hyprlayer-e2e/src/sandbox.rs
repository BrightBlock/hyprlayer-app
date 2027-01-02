use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{cli_assets, keeper::Keeper, windows_cli};

/// The resolver searches well-known install dirs whatever `PATH` says, so these are pinned
/// to a missing file to keep them off the network (`cli_assets` covers the CLI).
const ABSENT: [&str; 6] = ["claude", "codex", "antigravity", "opencode", "gh", "ollama"];

/// Fixed so fixture commits get the same SHA on every run.
const COMMIT_DATE: &str = "2026-01-01T00:00:00Z";

const GITCONFIG: &str = "[user]\n\tname = Hyprlayer E2E\n\temail = e2e@hyprlayer.invalid\n\
[commit]\n\tgpgsign = false\n[tag]\n\tgpgsign = false\n[init]\n\tdefaultBranch = main\n";
/// Git refuses paths past 260 characters without `longpaths`; a sandbox's worktrees nest deep.
/// libgit2 ignores `GIT_CONFIG_NOSYSTEM`, so Git for Windows' `autocrlf = true` is overridden here.
#[cfg(windows)]
const GITCONFIG_WINDOWS: &str = "[core]\n\tlongpaths = true\n\tautocrlf = false\n";

/// A CLI that is already installed and opted out: without the full telemetry
/// block the CLI re-enrolls a fresh install in anonymous telemetry, and without
/// `disableUpdateCheck` it asks GitHub for a newer release. `Sandbox::new` adds
/// `agentsInstalledVersion` and seeds `agents/<ver>`, or its first call fetches the bundle.
/// Windows seeds `windows_cli::STORE_DIR` and backs agent setup off instead.
pub(crate) const CLI_CONFIG: &str = r#"{
  "version": 4,
  "disableUpdateCheck": true,
  "autoUpdate": false,
  "telemetry": {
    "mode": "off",
    "installationId": "00000000-0000-4000-8000-000000000e2e",
    "deviceSalt": "00000000000000000000000000000e2e",
    "apiKeySource": "default",
    "lastFlush": 0,
    "lastConfigRefresh": 0,
    "lastEnrollmentCheck": 0
  }
}
"#;

/// A throwaway profile: its own `HOME`, app dirs, logs and fixture repos.
pub struct Sandbox {
    dir: Option<TempDir>,
    /// As the OS handed it out, before symlinks resolve (`/var` on macOS).
    pub given: PathBuf,
    pub root: PathBuf,
    pub home: PathBuf,
    pub app_config: PathBuf,
    pub app_data: PathBuf,
    pub logs: PathBuf,
    /// The server's working directory: a git repository with nothing in it,
    /// so input resolved against the daemon's cwd shows up rather than failing.
    pub cwd: PathBuf,
    pub git: PathBuf,
    pub hyprlayer: PathBuf,
    pub user_path: PathBuf,
    bin: PathBuf,
    tmp: PathBuf,
    run: PathBuf,
    extra_env: Vec<(&'static str, OsString)>,
    keeper: Keeper,
    #[cfg(windows)]
    tmp_holder: Option<std::process::Child>,
}

impl Sandbox {
    pub fn new() -> Self {
        Self::with_cli_version(cli_assets::CLI_VERSION)
    }

    pub fn with_cli_version(version: &str) -> Self {
        let git = find_tool("git");
        let hyprlayer = cli_assets::cli_for(version);
        let dir = tempfile::Builder::new()
            .prefix("hl-e2e-")
            .tempdir()
            .expect("create the sandbox dir");
        let given = dir.path().to_path_buf();
        let keeper = Keeper::start(&given);
        // `dunce`, as the server canonicalizes: no `\\?\` prefix on Windows.
        let root = dunce::canonicalize(&given).expect("canonicalize the sandbox");
        let sandbox = Self {
            home: root.join("home"),
            app_config: root.join("app-config"),
            app_data: root.join("app-data"),
            logs: root.join("logs"),
            cwd: root.join("daemon-cwd"),
            bin: root.join("bin"),
            extra_env: Vec::new(),
            tmp: root.join("tmp"),
            run: root.join("run"),
            user_path: root.join("user-path"),
            dir: Some(dir),
            given,
            root,
            git,
            hyprlayer,
            keeper,
            #[cfg(windows)]
            tmp_holder: None,
        };
        for dir in [
            &sandbox.home,
            &sandbox.app_config,
            &sandbox.app_data,
            &sandbox.logs,
            &sandbox.cwd,
            &sandbox.bin,
            &sandbox.tmp,
            &sandbox.run,
        ] {
            std::fs::create_dir_all(dir).expect("create a sandbox dir");
        }
        // Only these two on PATH: the CLI's own lookups would otherwise find
        // gh and the providers beside hyprlayer in /opt/homebrew/bin.
        #[cfg(unix)]
        for (name, tool) in [("git", &sandbox.git), ("hyprlayer", &sandbox.hyprlayer)] {
            std::os::unix::fs::symlink(tool, sandbox.bin.join(name)).expect("link a tool");
        }
        // `git.exe` is a shim that finds its install beside it, so git's own dir goes on PATH
        // (`path_var`), and `hyprlayer` there is the wrapper.
        #[cfg(windows)]
        let sandbox = sandbox.hold_tmp().isolate_cli(version);
        let cli_config = sandbox.cli_config();
        let cli_dir = cli_config.parent().expect("CLI config dir");
        std::fs::create_dir_all(cli_dir).expect("create the CLI config dir");
        let mut config: Value = serde_json::from_str(CLI_CONFIG).expect("CLI_CONFIG is JSON");
        config["agentsInstalledVersion"] = json!(version);
        if cfg!(windows) {
            config["lastAgentCheck"] = json!(unix_now());
        }
        std::fs::write(
            &cli_config,
            serde_json::to_vec_pretty(&config).expect("encode the CLI config"),
        )
        .expect("seed the CLI config");
        let store = if cfg!(windows) {
            windows_cli::STORE_DIR
        } else {
            "agents"
        };
        cli_assets::seed(version, &cli_dir.join(store).join(version));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&sandbox.run, std::fs::Permissions::from_mode(0o700))
                .expect("narrow the runtime dir");
        }
        #[cfg(unix)]
        let gitconfig = GITCONFIG.to_string();
        #[cfg(windows)]
        let gitconfig = format!("{GITCONFIG}{GITCONFIG_WINDOWS}");
        std::fs::write(sandbox.home.join(".gitconfig"), gitconfig).expect("write .gitconfig");
        sandbox.write_settings();
        sandbox.git(
            &sandbox.cwd,
            &["init", "--quiet", "--initial-branch", "main"],
        );
        sandbox
    }

    // WHY: Git's MSYS programs all share the `/tmp` of the first one running, so it must outlive every sandbox.
    // Setting TEMP is not enough: portable-pty gives a PTY agent the registry's, under this sandbox's USERPROFILE.
    #[cfg(windows)]
    fn hold_tmp(mut self) -> Self {
        use std::io::{BufRead, BufReader};
        use std::process::Stdio;

        let mut holder = Command::new(self.sh())
            .args(["-c", "echo held; read -r _"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the shell that holds /tmp");
        let mut held = String::new();
        BufReader::new(holder.stdout.as_mut().expect("stdout piped"))
            .read_line(&mut held)
            .expect("hear from the shell that holds /tmp");
        assert_eq!(held.trim_end(), "held");
        self.tmp_holder = Some(holder);
        self
    }

    /// Replaces the CLI with `bin/sandbox_cli.rs`, which cargo builds beside the test binaries.
    #[cfg(windows)]
    fn isolate_cli(mut self, version: &str) -> Self {
        let wrapper = crate::journey::target_and_profile()
            .1
            .join("sandbox_cli.exe");
        let staged = self.bin.join("hyprlayer.exe");
        std::fs::hard_link(&wrapper, &staged)
            .or_else(|_| hyprlayer_core::process::copy_executable(&wrapper, &staged))
            .unwrap_or_else(|e| panic!("stage the CLI wrapper {}: {e}", wrapper.display()));
        let real = std::mem::replace(&mut self.hyprlayer, staged);
        self.set_env("HYPRLAYER_E2E_CLI_VERSION", version);
        self.set_env("HYPRLAYER_E2E_REAL_CLI", real);
        self
    }

    fn write_settings(&self) {
        let mut pins = serde_json::Map::new();
        pins.insert("git".into(), json!(self.git));
        pins.insert("hyprlayer".into(), json!(self.hyprlayer));
        for name in ABSENT {
            if name != "antigravity" {
                pins.insert(name.into(), json!(self.absent(name)));
            }
        }
        let settings = json!({
            "binaryOverrides": pins,
            "providers": {
                "antigravity": {
                    "binaryPath": self.absent("antigravity"),
                }
            }
        });
        std::fs::write(
            self.app_config.join("settings.json"),
            serde_json::to_vec_pretty(&settings).expect("encode settings"),
        )
        .expect("write settings.json");
    }

    /// The same path under the uncanonicalized root, to prove the server
    /// canonicalizes what it registers.
    pub fn as_given(&self, path: &Path) -> PathBuf {
        match path.strip_prefix(&self.root) {
            Ok(rest) => self.given.join(rest),
            Err(_) => path.to_path_buf(),
        }
    }

    /// The hyprlayer CLI's config, which it resolves from `HOME` (roaming AppData on Windows).
    pub fn cli_config(&self) -> PathBuf {
        let base = if cfg!(target_os = "macos") {
            self.home.join("Library").join("Application Support")
        } else if cfg!(windows) {
            self.home.join("AppData").join("Roaming")
        } else {
            self.home.join(".config")
        };
        base.join("hyprlayer").join("config.json")
    }

    /// Where the server binds: `$XDG_RUNTIME_DIR` on Linux, a named pipe on Windows, else the data dir.
    pub fn socket(&self) -> PathBuf {
        if cfg!(windows) {
            hyprlayer_server::socket::bind_path(&self.app_data)
        } else if cfg!(target_os = "linux") {
            let hash = hyprlayer_server::socket::profile_hash(&self.app_data);
            self.run.join("hyprlayer").join(format!("{hash}.sock"))
        } else {
            self.app_data.join("hyprlayer.sock")
        }
    }

    pub fn runtime_dir(&self) -> PathBuf {
        let hash = hyprlayer_server::socket::profile_hash(&self.app_data);
        if cfg!(target_os = "linux") {
            self.run.join("hyprlayer").join(hash)
        } else {
            self.tmp.join(format!("hl-{hash}"))
        }
    }

    /// The server's whole environment. Nothing is inherited but Windows' system vars: the shell may
    /// export the release profile's `HYPRLAYER_APP_DATA_DIR`.
    pub fn server_env(&self) -> Vec<(&'static str, OsString)> {
        let mut env = vec![
            ("HOME", self.home.clone().into()),
            ("USER", "e2e".into()),
            ("LOGNAME", "e2e".into()),
            ("PATH", self.path_var()),
            ("SHELL", "/bin/sh".into()),
            ("TMPDIR", self.tmp.clone().into()),
            ("XDG_RUNTIME_DIR", self.run.clone().into()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("HYPRLAYER_APP_CONFIG_DIR", self.app_config.clone().into()),
            ("HYPRLAYER_APP_DATA_DIR", self.app_data.clone().into()),
            ("HYPRLAYER_APP_LOG_DIR", self.logs.clone().into()),
            ("HYPRLAYER_LOG", "debug".into()),
            ("HYPRLAYER_USER_PATH_FILE", self.user_path.clone().into()),
        ];
        #[cfg(windows)]
        env.extend(self.windows_env());
        env.extend(self.extra_env.iter().cloned());
        env
    }

    /// Known folders under `AppData` expand `%USERPROFILE%`, so it is what moves them; the
    /// rest is what Winsock, `cmd` and git need from an otherwise empty environment.
    #[cfg(windows)]
    fn windows_env(&self) -> Vec<(&'static str, OsString)> {
        let mut env = vec![
            ("USERPROFILE", self.home.clone().into()),
            ("APPDATA", self.home.join("AppData").join("Roaming").into()),
            (
                "LOCALAPPDATA",
                self.home.join("AppData").join("Local").into(),
            ),
            ("USERNAME", "e2e".into()),
            ("TEMP", self.tmp.clone().into()),
            ("TMP", self.tmp.clone().into()),
        ];
        for key in ["SystemRoot", "SystemDrive", "windir", "ComSpec", "PATHEXT"] {
            if let Some(value) = std::env::var_os(key) {
                env.push((key, value));
            }
        }
        env
    }

    fn path_var(&self) -> OsString {
        #[cfg(unix)]
        let dirs = vec![
            self.bin.clone(),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
            PathBuf::from("/usr/sbin"),
            PathBuf::from("/sbin"),
        ];
        #[cfg(windows)]
        let dirs = {
            let system_root =
                PathBuf::from(std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into()));
            vec![
                self.bin.clone(),
                self.git.parent().expect("git's dir").to_path_buf(),
                system_root.join("System32"),
                system_root.join("System32/WindowsPowerShell/v1.0"),
                system_root,
            ]
        };
        std::env::join_paths(dirs).expect("join PATH")
    }

    /// Runs git with the server's environment and fixed commit dates; fails
    /// the test on a non-zero exit.
    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = Command::new(&self.git)
            .arg("-C")
            .arg(dir)
            .args(args)
            .env_clear()
            .envs(self.server_env())
            .env("GIT_AUTHOR_DATE", COMMIT_DATE)
            .env("GIT_COMMITTER_DATE", COMMIT_DATE)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} in {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// A stub standing in for one of the `ABSENT` binaries. Repinning the
    /// override is the whole job: `PATH` alone would not do it, because the
    /// resolver also searches well-known install dirs and would find the host's
    /// real provider there.
    pub fn stage_tool(&self, name: &str, script: &str) -> PathBuf {
        let path = self.write_script(&self.bin.join(name), script);
        self.pin_tool(name, &path);
        path
    }

    // WHY: on Windows a `#!/bin/sh` stub runs through `<path>.exe`, a shim onto Git for Windows' sh.
    pub fn write_script(&self, path: &Path, script: &str) -> PathBuf {
        hyprlayer_core::process::write_executable(path, script).expect("write a stub script");
        #[cfg(unix)]
        let run = path.to_path_buf();
        #[cfg(windows)]
        let run = self.shim_script(path);
        run
    }

    #[cfg(unix)]
    pub fn sh(&self) -> PathBuf {
        PathBuf::from("/bin/sh")
    }

    #[cfg(windows)]
    pub fn sh(&self) -> PathBuf {
        self.git
            .ancestors()
            .map(|dir| dir.join("usr/bin/sh.exe"))
            .find(|sh| sh.is_file())
            .unwrap_or_else(|| {
                panic!(
                    "the E2E harness runs its `#!/bin/sh` stubs with Git for Windows' sh.exe, which was not found above {}",
                    self.git.display()
                )
            })
    }

    #[cfg(windows)]
    fn shim_script(&self, script: &Path) -> PathBuf {
        let shell = self.sh();
        let shim = crate::journey::target_and_profile().1.join("sh_stub.exe");
        let staged = script.with_extension("exe");
        std::fs::write(script.with_extension("shell"), shell.display().to_string())
            .expect("write the shim's .shell file");
        // WHY: a restaged stub may still be running, and Windows refuses to replace a running exe.
        if !staged.is_file() {
            std::fs::hard_link(&shim, &staged)
                .or_else(|_| hyprlayer_core::process::copy_executable(&shim, &staged))
                .unwrap_or_else(|e| panic!("stage the sh shim {}: {e}", shim.display()));
        }
        staged
    }

    // WHY: a stub still running from the last step keeps its own file: a new inode on unix, and on Windows,
    // which refuses to replace a running exe, the old exe renamed aside. `run` is what `stage_tool` returned.
    pub fn restage_script(&self, run: &Path, script: &str) -> PathBuf {
        let path = run.with_extension("");
        let next = path.with_extension("next");
        hyprlayer_core::process::write_executable(&next, script).expect("write the next stub");
        std::fs::rename(&next, &path).expect("swap the stub in");
        #[cfg(unix)]
        let run = path;
        #[cfg(windows)]
        let run = {
            set_aside(run);
            // WHY: a real upgrade brings a file with a time of its own, and a link to the shim keeps the old one.
            let shim = crate::journey::target_and_profile().1.join("sh_stub.exe");
            hyprlayer_core::process::copy_executable(&shim, run)
                .and_then(|()| std::fs::File::options().write(true).open(run))
                .and_then(|exe| exe.set_modified(std::time::SystemTime::now()))
                .unwrap_or_else(|e| panic!("stage the next {}: {e}", run.display()));
            self.shim_script(&path)
        };
        run
    }

    pub fn restage_binary(&self, run: &Path, exe: &Path) -> PathBuf {
        #[cfg(unix)]
        {
            let next = run.with_extension("next");
            hyprlayer_core::process::copy_executable(exe, &next).expect("copy the next stub");
            std::fs::rename(&next, run).expect("swap the stub in");
        }
        #[cfg(windows)]
        {
            set_aside(run);
            hyprlayer_core::process::copy_executable(exe, run).expect("copy the next stub");
        }
        run.to_path_buf()
    }

    /// Links a built stub into `bin` as `name`, so it can find files relative to its own path.
    pub fn stage_binary(&self, name: &str, exe: &Path) -> PathBuf {
        let path = self
            .bin
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        // macOS assesses each new executable file on first exec, for minutes when syspolicyd is
        // backed up; a hard link shares the one already assessed.
        std::fs::hard_link(exe, &path)
            .or_else(|_| hyprlayer_core::process::copy_executable(exe, &path))
            .expect("stage a binary");
        self.pin_tool(name, &path);
        path
    }

    /// Installs a stub where an `ABSENT` pin already points, as an install the
    /// running server was not told about would.
    pub fn install_absent(&self, name: &str, script: &str) -> PathBuf {
        assert!(ABSENT.contains(&name), "{name} is not pinned absent");
        let path = self.root.join("absent").join(name);
        std::fs::create_dir_all(path.parent().expect("absent dir")).expect("create the absent dir");
        let run = self.write_script(&path, script);
        assert_eq!(
            run,
            self.absent(name),
            "{name}'s stub is where its pin points"
        );
        run
    }

    // WHY: on Windows the pin names the shim `write_script` stages, so an install lands where it points.
    fn absent(&self, name: &str) -> PathBuf {
        self.root
            .join("absent")
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    }

    /// Lets one of the `ABSENT` pins reach a real binary on the host. Only a
    /// scenario that deliberately leaves the sandbox — a live-network test —
    /// should call this; it is the one hole in the "keep the network out" pin.
    pub fn unpin_tool(&self, name: &str) -> PathBuf {
        let tool = match name {
            "antigravity" => "agy",
            other => other,
        };
        let real = find_tool(tool);
        self.pin_tool(name, &real);
        real
    }

    fn pin_tool(&self, name: &str, path: &Path) {
        assert!(ABSENT.contains(&name), "{name} has no sandbox override");
        self.write_pin(name, path);
    }

    pub fn pin_cli(&self, path: &Path) {
        self.write_pin("hyprlayer", path);
    }

    pub fn link_agent_bundle(&self) {
        let output = Command::new(&self.hyprlayer)
            .args(["ai", "reinstall"])
            .env_clear()
            .envs(self.server_env())
            .current_dir(&self.home)
            .output()
            .expect("run hyprlayer ai reinstall");
        assert!(
            output.status.success(),
            "hyprlayer ai reinstall failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    pub fn leave_out(&mut self, tools: &[&str]) {
        let settings_path = self.app_config.join("settings.json");
        let mut settings = self.read_json(&settings_path);
        let pins = settings["binaryOverrides"].as_object_mut().expect("pins");
        pins.retain(|name, _| !tools.contains(&name.as_str()));
        std::fs::write(&settings_path, settings.to_string()).expect("write settings.json");
        // WHY: the resolver also looks along PATH, where a Linux host has its own copies in /usr/bin.
        #[cfg(unix)]
        let path = self.root.join("no-tools").into_os_string();
        #[cfg(windows)]
        let path = std::env::join_paths(
            std::env::split_paths(&self.path_var()).filter(|dir| *dir != self.bin),
        )
        .expect("join PATH");
        self.set_env("PATH", path);
    }

    fn write_pin(&self, name: &str, path: &Path) {
        let settings_path = self.app_config.join("settings.json");
        let mut settings = self.read_json(&settings_path);
        if name == "antigravity" {
            settings["providers"]["antigravity"]["binaryPath"] = json!(path);
        } else {
            settings["binaryOverrides"][name] = json!(path);
        }
        std::fs::write(
            &settings_path,
            serde_json::to_vec_pretty(&settings).expect("encode settings"),
        )
        .expect("repin a tool");
    }

    /// An extra variable for the server's otherwise-cleared environment, for a
    /// credential a live test needs (`GH_TOKEN`) that no sandbox path supplies.
    pub fn set_env(&mut self, key: &'static str, value: impl Into<OsString>) {
        self.extra_env.push((key, value.into()));
    }

    pub fn ends_with_test(&self, server: u32) {
        self.keeper.server(server);
    }

    pub(crate) fn container_ends_with_test(&self, name: &str) {
        self.keeper.container(name);
    }

    /// A committed repository at `~/code/<name>` on `main`.
    pub fn fixture_repo(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let repo = self.home.join("code").join(name);
        std::fs::create_dir_all(&repo).expect("create the fixture repo");
        self.git(&repo, &["init", "--quiet", "--initial-branch", "main"]);
        for (path, content) in files {
            let file = repo.join(path);
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent).expect("create a fixture dir");
            }
            std::fs::write(file, content).expect("write a fixture file");
        }
        self.git(&repo, &["add", "--all"]);
        self.git(&repo, &["commit", "--quiet", "--message", "Initial commit"]);
        repo
    }

    pub fn branch_exists(&self, repo: &Path, branch: &str) -> bool {
        !self
            .git(repo, &["branch", "--list", branch])
            .trim()
            .is_empty()
    }

    /// The paths `git worktree list` reports for `repo`.
    pub fn worktrees(&self, repo: &Path) -> Vec<String> {
        self.git(repo, &["worktree", "list", "--porcelain"])
            .lines()
            .filter_map(|line| line.strip_prefix("worktree "))
            .map(str::to_string)
            .collect()
    }

    /// Each entry of `dir` with its symlink target, if any, sorted.
    pub fn listing(&self, dir: &Path) -> Value {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Value::Null;
        };
        let mut listed: Vec<(String, Value)> = entries
            .flatten()
            .map(|entry| {
                // WHY: Windows can only follow a relative link written with `\`; goldens spell it with `/`.
                let target = std::fs::read_link(entry.path())
                    .map(|t| match cfg!(windows) && t.is_relative() {
                        true => json!(t.display().to_string().replace('\\', "/")),
                        false => json!(t),
                    })
                    .unwrap_or(Value::Null);
                (entry.file_name().to_string_lossy().into_owned(), target)
            })
            .collect();
        listed.sort_by(|a, b| a.0.cmp(&b.0));
        Value::Object(listed.into_iter().collect())
    }

    /// Everything the server has logged so far, across its daily files.
    pub fn server_log(&self) -> String {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&self.logs)
            .map(|entries| entries.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        files.retain(|f| {
            f.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("hyprlayer-server."))
        });
        files.sort();
        files.iter().filter_map(|f| self.read(f)).collect()
    }

    pub fn read(&self, path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    pub fn read_json(&self, path: &Path) -> Value {
        self.read(path)
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or(Value::Null)
    }

    /// `git --version` and `hyprlayer --version`, for `environment.json`.
    pub fn tool_versions(&self) -> Value {
        let version = |tool: &Path| {
            Command::new(tool)
                .arg("--version")
                .env_clear()
                .envs(self.server_env())
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default()
        };
        json!({ "git": version(&self.git), "hyprlayer": version(&self.hyprlayer) })
    }
}

impl Default for Sandbox {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        crate::server::reap_sandbox(
            &[
                format!("{}/", self.given.display()),
                format!("{}/", self.root.display()),
            ],
            std::slice::from_ref(&self.app_data),
        );
        #[cfg(windows)]
        if let Some(mut holder) = self.tmp_holder.take() {
            let _ = holder.kill().and_then(|()| holder.wait());
        }
        if std::env::var_os("HYPRLAYER_E2E_KEEP").is_some()
            && let Some(dir) = self.dir.take()
        {
            eprintln!("keeping the sandbox at {}", dir.keep().display());
        }
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |age| age.as_secs())
}

/// `name` on this process's `PATH`, then the install dirs the server's own
/// resolver searches. Missing prerequisites fail loudly rather than skip.
fn find_tool(name: &str) -> PathBuf {
    let home = std::env::home_dir();
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    if let Some(home) = home {
        dirs.extend([home.join(".cargo/bin"), home.join(".local/bin")]);
    }
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    dirs.into_iter()
        .map(|dir| dir.join(&file))
        .filter_map(|candidate| exact_name(candidate, &file))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| {
            panic!("the E2E harness needs `{name}` installed; it was not found on PATH")
        })
}

/// Windows matches names without case; the desktop's `Hyprlayer.exe` must never stand in for the CLI.
#[cfg(windows)]
fn exact_name(candidate: PathBuf, file: &str) -> Option<PathBuf> {
    // Resolved first: an SSH session can't traverse WinGet's links (os error 448).
    let real = std::fs::read_link(&candidate).unwrap_or(candidate);
    let listed = std::fs::read_dir(real.parent()?).ok()?.flatten();
    listed
        .into_iter()
        .any(|entry| entry.file_name() == file)
        .then_some(real)
}

#[cfg(unix)]
fn exact_name(candidate: PathBuf, _: &str) -> Option<PathBuf> {
    Some(candidate)
}

#[cfg(windows)]
fn set_aside(exe: &Path) {
    if exe.exists() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        std::fs::rename(exe, exe.with_extension(format!("old-{nanos}.exe")))
            .unwrap_or_else(|e| panic!("set {} aside: {e}", exe.display()));
    }
}
