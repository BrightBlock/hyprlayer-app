//! Starts this machine's server when the person logs in, through the platform's own service
//! manager: a systemd user unit on Linux, a LaunchAgent on macOS, a Task Scheduler task on
//! Windows.
//!
//! The service never runs a binary of its own choosing. It runs a launcher in the app's data
//! directory, `<app data dir>/server-autostart/start` (`start.cmd` on Windows), which runs the
//! binary named in `target` beside it. The desktop rewrites `target` with every swap record it
//! writes, every rollback and every kept server (`supervisor::point_autostart`), so whatever the
//! service starts, at boot or after a crash, is the server `server_to_start` would pick: an
//! update's target, the kept server it replaced once that target failed, never an older build.
//!
//! The service restarts only a server that died on a signal (`Restart=on-abnormal`). A swap
//! stops the server cleanly, so the service never starts one mid-swap, and a start that loses
//! the profile lock to the desktop's own (`runtime_in_use`, exit 1) is not retried. launchd's
//! `Crashed` misses a `kill -9`, so on macOS the launcher stays the server's parent and hands
//! launchd its own exit: the server's signal when it died on one, else 0, for
//! `SuccessfulExit = false` to restart. launchd stops a job by its process group, so the server
//! still gets launchd's SIGTERM. Task Scheduler restarts a task only when it fails to launch,
//! never on its exit code, so on Windows `start.cmd` restarts the server itself. A kill there
//! also ends it with exit 1, so the launcher tells a lost lock apart by the `runtime_in_use`
//! line the server writes to stderr.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::paths::AppPaths;

const DIR: &str = "server-autostart";
const TARGET: &str = "target";
/// The service name `install` registered, so a remedy names the unit that exists.
const NAME: &str = "name";
/// In the app's config dir: the person turned autostart off.
const OFF: &str = "server-autostart-off";
const LAUNCHER: &str = if cfg!(windows) { "start.cmd" } else { "start" };
/// The task definition last registered, as `schtasks /XML` reads it, so it is registered
/// again only on change.
const TASK_XML: &str = "task.xml";
/// An older install's marker for its `Run` value, removed once the task replaces it.
const RUN_WRITTEN: &str = "run";
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
/// In the log dir: what the server the Windows launcher started last wrote to stderr.
const LAUNCHER_STDERR: &str = "autostart-stderr.log";
/// How long the Windows launcher waits before it starts a crashed server again.
const RESTART_SECS: u32 = 60;

pub mod remote;

/// Set it to keep a launch from installing a service: a test, a sandbox, a dev run.
pub const DISABLE_ENV: &str = "HYPRLAYER_NO_AUTOSTART";

/// Whether the person leaves autostart on. On unless they turned it off.
pub fn enabled(app_config_dir: &Path) -> bool {
    !app_config_dir.join(OFF).exists()
}

pub fn set_enabled(app_config_dir: &Path, on: bool) -> std::io::Result<()> {
    let marker = app_config_dir.join(OFF);
    match on {
        true => match std::fs::remove_file(marker) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
        false => std::fs::write(marker, ""),
    }
}

fn dir(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(DIR)
}

/// What the service runs.
pub fn launcher(app_data_dir: &Path) -> PathBuf {
    dir(app_data_dir).join(LAUNCHER)
}

/// A launcher is installed: the service, if the platform has one, runs it.
pub fn installed(app_data_dir: &Path) -> bool {
    launcher(app_data_dir).is_file()
}

/// The command that stops this profile's server through the service that starts it, when one
/// is installed.
pub fn stop_service_command(app_data_dir: &Path) -> Option<String> {
    let name = service(app_data_dir)?;
    Some(match Manager::this_platform() {
        Manager::Systemd => format!("systemctl --user stop {name}.service"),
        Manager::Launchd => format!("launchctl bootout gui/$(id -u)/{name}"),
        Manager::TaskScheduler => format!("schtasks /End /TN {name}"),
    })
}

/// The command that kills `server_pid` through the service and starts it again, for a server
/// that stopped answering: only when the service runs that pid, since a restart beside a server
/// the desktop spawned loses the profile lock to it. Task Scheduler ends only the launcher, so
/// it has none. Runs the service manager, so call it off the async threads.
pub fn restart_service_command(app_data_dir: &Path, server_pid: u32) -> Option<String> {
    let name = service(app_data_dir)?;
    match Manager::this_platform() {
        Manager::Systemd => (systemd_main_pid(&name)? == server_pid)
            .then(|| format!("systemctl --user restart {name}.service")),
        Manager::Launchd => {
            // The job's pid is the launcher, the server's parent.
            let job = launchd_pid(&name)?;
            (job == server_pid || parent_pid(server_pid) == Some(job))
                .then(|| format!("launchctl kickstart -k gui/$(id -u)/{name}"))
        }
        Manager::TaskScheduler => None,
    }
}

fn systemd_main_pid(name: &str) -> Option<u32> {
    let unit = format!("{name}.service");
    command_output(
        "systemctl",
        &["--user", "show", "-p", "MainPID", "--value", &unit],
    )
    .ok()?
    .trim()
    .parse()
    .ok()
    .filter(|pid| *pid != 0)
}

fn launchd_pid(name: &str) -> Option<u32> {
    launchd_job(name)?.1
}

/// The loaded job's domain target and the pid it runs; `None` when no job is loaded.
fn launchd_job(name: &str) -> Option<(String, Option<u32>)> {
    let uid = command_output("id", &["-u"]).ok()?;
    let job = format!("gui/{}/{name}", uid.trim());
    let printed = command_output("launchctl", &["print", &job]).ok()?;
    let pid = printed
        .lines()
        .find_map(|line| line.trim().strip_prefix("pid = "))
        .and_then(|pid| pid.trim().parse().ok());
    Some((job, pid))
}

fn parent_pid(pid: u32) -> Option<u32> {
    command_output("ps", &["-o", "ppid=", "-p", &pid.to_string()])
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// The name an installed service goes by.
fn service(app_data_dir: &Path) -> Option<String> {
    let name = std::fs::read_to_string(dir(app_data_dir).join(NAME)).ok()?;
    let name = name.trim();
    (installed(app_data_dir) && !name.is_empty()).then(|| name.to_string())
}

/// The binary an installed launcher runs.
pub fn target(app_data_dir: &Path) -> Option<PathBuf> {
    std::fs::read_to_string(dir(app_data_dir).join(TARGET))
        .ok()
        .map(|t| PathBuf::from(t.trim_end()))
        .filter(|t| !t.as_os_str().is_empty())
}

/// Points an installed launcher at `bin`. Returns whether it moved; with no launcher it does
/// nothing, so a desktop that never installed one writes nothing here.
pub fn point(app_data_dir: &Path, bin: &Path) -> std::io::Result<bool> {
    if !installed(app_data_dir) || target(app_data_dir).as_deref() == Some(bin) {
        return Ok(false);
    }
    let text = bin
        .to_str()
        .filter(|t| !t.contains(['\n', '\r']))
        .ok_or_else(|| {
            std::io::Error::other(format!("{} is not a path to start", bin.display()))
        })?;
    write_atomic(&dir(app_data_dir).join(TARGET), text)?;
    Ok(true)
}

fn write_atomic(path: &Path, bytes: impl AsRef<[u8]>) -> std::io::Result<()> {
    let part = path.with_extension("part");
    std::fs::write(&part, bytes)?;
    std::fs::rename(part, path)
}

/// Writes `bytes` at `path` unless it already holds them. Returns whether it wrote.
fn write_if_changed(path: &Path, bytes: impl AsRef<[u8]>) -> std::io::Result<bool> {
    let bytes = bytes.as_ref();
    if std::fs::read(path).is_ok_and(|held| held == bytes) {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_atomic(path, bytes)?;
    Ok(true)
}

/// A path the launcher can carry: no line breaks, and on Windows nothing `cmd` expands.
fn plain(path: &Path) -> Result<&str, String> {
    path.to_str()
        .filter(|p| !p.contains(['\n', '\r']))
        .filter(|p| !cfg!(windows) || !p.contains(['%', '"']))
        .ok_or_else(|| format!("{} can't be written into a launcher", path.display()))
}

pub(crate) fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The unix launcher: the profile's dirs, as the desktop's own spawn passes them, then the
/// target binary. For systemd it replaces the shell, so the service manager's signals reach the
/// server; for launchd the shell waits on it and maps its exit (`LAUNCHD_EXIT`).
pub fn render_sh_launcher(
    paths: &AppPaths,
    target_file: &Path,
    manager: Manager,
) -> Result<String, String> {
    let env = env_pairs(paths)?
        .into_iter()
        .map(|(key, value)| format!("{key}={}; export {key}\n", sh_quote(value)))
        .collect::<String>();
    let start = format!("\"$(cat {})\" serve\n", sh_quote(plain(target_file)?));
    let run = match manager {
        Manager::Launchd => format!("{start}{LAUNCHD_EXIT}"),
        _ => format!("exec {start}"),
    };
    Ok(format!(
        "#!/bin/sh\n\
         # Written by Hyprlayer. It starts the server named in target, which Hyprlayer\n\
         # rewrites at each server update. Turn it off in Settings, Servers.\n\
         {env}{run}"
    ))
}

/// After the server, in a launchd launcher: launchd restarts any exit but 0 and can't tell a
/// signal from an exit code. A death by a signal systemd counts as unclean passes on; any other
/// end (a clean stop, a lost profile lock, SIGTERM) exits 0 and stays stopped.
pub(crate) const LAUNCHD_EXIT: &str = "code=$?\n\
    case $code in 129|130|141|143) exit 0 ;; esac\n\
    [ \"$code\" -gt 128 ] && exit \"$code\"\n\
    exit 0\n";

/// The Windows launcher, run hidden through `conhost --headless`. It starts the server named
/// in `target` again `RESTART_SECS` after any end but a clean stop (exit 0) or a lost profile
/// lock (exit 1 with `runtime_in_use` on stderr), reading `target` afresh each time.
pub fn render_cmd_launcher(paths: &AppPaths, target_file: &Path) -> Result<String, String> {
    let env = env_pairs(paths)?
        .into_iter()
        .map(|(key, value)| format!("set \"{key}={value}\"\r\n"))
        .collect::<String>();
    Ok(format!(
        "@echo off\r\n\
         rem Written by Hyprlayer. It starts the server named in target, which Hyprlayer\r\n\
         rem rewrites at each server update, and starts it again after a crash.\r\n\
         rem Turn it off in Settings, Servers.\r\n\
         {env}if not exist \"{log}\" mkdir \"{log}\"\r\n\
         :start\r\n\
         set /p bin=<\"{target}\"\r\n\
         \"%bin%\" serve 2>\"{stderr}\"\r\n\
         set code=%errorlevel%\r\n\
         if \"%code%\"==\"0\" exit /b 0\r\n\
         if \"%code%\"==\"1\" findstr /b /l /c:\"runtime_in_use\" \"{stderr}\" >nul && exit /b 0\r\n\
         timeout /t {RESTART_SECS} /nobreak >nul\r\n\
         goto start\r\n",
        target = plain(target_file)?,
        log = plain(&paths.log)?,
        stderr = plain(&paths.log.join(LAUNCHER_STDERR))?,
    ))
}

fn env_pairs(paths: &AppPaths) -> Result<Vec<(&'static str, &str)>, String> {
    Ok(vec![
        ("HYPRLAYER_APP_CONFIG_DIR", plain(&paths.config)?),
        ("HYPRLAYER_APP_DATA_DIR", plain(&paths.data)?),
        (hyprlayer_server::logging::LOG_DIR_ENV, plain(&paths.log)?),
    ])
}

/// systemd unescapes `\`, `"`, `%` specifiers and `$` variables in `ExecStart`.
fn systemd_quote(text: &str) -> String {
    let escaped = text
        .replace('\\', r"\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!("\"{escaped}\"")
}

/// `args` as an `ExecStart` line, each quoted so systemd expands nothing in it.
pub fn systemd_exec(args: &[&str]) -> Result<String, String> {
    if args.iter().any(|a| a.contains(['\n', '\r'])) {
        return Err("a unit line can't hold a line break".into());
    }
    Ok(args
        .iter()
        .map(|a| systemd_quote(a))
        .collect::<Vec<_>>()
        .join(" "))
}

/// A user unit that runs `exec`, an `ExecStart` line, at login, or at boot with lingering. It
/// restarts only a server that died on a signal: a stop for an update or `hyprlayer-server
/// stop` exits 0 and stays stopped, and a start that finds the profile's server already
/// running exits 1.
pub fn render_systemd_unit(description: &str, exec: &str) -> Result<String, String> {
    if [description, exec].iter().any(|a| a.contains(['\n', '\r'])) {
        return Err("a unit line can't hold a line break".into());
    }
    Ok(format!(
        "# Written by Hyprlayer. Turn it off in Settings, Servers.\n\
         [Unit]\n\
         Description={description}\n\
         Documentation=https://github.com/BrightBlock/hyprlayer-app\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={exec}\n\
         Restart=on-abnormal\n\
         RestartSec=5\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n"
    ))
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// A LaunchAgent that starts `program`, a launcher ending in `LAUNCHD_EXIT`, when the person
/// logs in, and again after it exits non-zero: the server died on a signal. `sessions` is
/// `Aqua` for a desktop login; a host reached over ssh adds `Background`.
pub fn render_launchd_plist(label: &str, program: &[&str], sessions: &[&str]) -> String {
    let strings = |items: &[&str]| {
        items
            .iter()
            .map(|item| format!("    <string>{}</string>\n", xml_escape(item)))
            .collect::<String>()
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <!-- Written by Hyprlayer. Turn it off in Settings, Servers. -->\n\
         <plist version=\"1.0\">\n\
         <dict>\n  \
         <key>Label</key>\n  <string>{label}</string>\n  \
         <key>ProgramArguments</key>\n  <array>\n{program}  </array>\n  \
         <key>RunAtLoad</key>\n  <true/>\n  \
         <key>KeepAlive</key>\n  <dict>\n    <key>SuccessfulExit</key>\n    <false/>\n  </dict>\n  \
         <key>LimitLoadToSessionType</key>\n  <array>\n{sessions}  </array>\n\
         </dict>\n\
         </plist>\n",
        label = xml_escape(label),
        program = strings(program),
        sessions = strings(sessions),
    )
}

/// A Task Scheduler task that runs the launcher when `user` (a SID) logs in, as that
/// user, unelevated, and only while they are logged in, so registering it needs no admin
/// rights. `conhost --headless` runs the console launcher with no window. Task Scheduler's own
/// restart covers only a launch that fails; the launcher restarts a crashed server. Priority 5
/// is a normal process: the default, 7, would start the server below normal.
pub fn render_scheduled_task(
    user: &str,
    system_root: &Path,
    launcher: &Path,
) -> Result<String, String> {
    if user.contains(['\n', '\r']) {
        return Err("a task can't run as a user with a line break in its name".into());
    }
    let system32 = system_root.join("System32");
    let arguments = format!(
        "--headless \"{}\" /d /c \"{}\"",
        plain(&system32.join("cmd.exe"))?,
        plain(launcher)?,
    );
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n\
         <!-- Written by Hyprlayer. Turn it off in Settings, Servers. -->\r\n\
         <Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n  \
         <RegistrationInfo>\r\n    \
         <Description>Hyprlayer server, started at login</Description>\r\n  \
         </RegistrationInfo>\r\n  \
         <Triggers>\r\n    <LogonTrigger>\r\n      <UserId>{user}</UserId>\r\n    </LogonTrigger>\r\n  </Triggers>\r\n  \
         <Principals>\r\n    <Principal id=\"Author\">\r\n      <UserId>{user}</UserId>\r\n      \
         <LogonType>InteractiveToken</LogonType>\r\n      <RunLevel>LeastPrivilege</RunLevel>\r\n    \
         </Principal>\r\n  </Principals>\r\n  \
         <Settings>\r\n    \
         <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\r\n    \
         <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\r\n    \
         <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\r\n    \
         <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\r\n    \
         <Priority>5</Priority>\r\n    \
         <RestartOnFailure>\r\n      <Interval>PT1M</Interval>\r\n      <Count>3</Count>\r\n    </RestartOnFailure>\r\n  \
         </Settings>\r\n  \
         <Actions Context=\"Author\">\r\n    <Exec>\r\n      \
         <Command>{conhost}</Command>\r\n      <Arguments>{arguments}</Arguments>\r\n    \
         </Exec>\r\n  </Actions>\r\n\
         </Task>\r\n",
        user = xml_escape(user),
        conhost = xml_escape(plain(&system32.join("conhost.exe"))?),
        arguments = xml_escape(&arguments),
    ))
}

/// The file `schtasks /XML` reads: UTF-16LE with its byte order mark, as the XML declares.
fn utf16_file(text: &str) -> Vec<u8> {
    std::iter::once(0xFEFF)
        .chain(text.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// The name a profile's service goes by. The default profile's is its identifier's. A
/// `--profile-dir` profile keeps its data in `<dir>/data` and shares its identifier with any
/// other profile launched the same way, so its name adds a hash of that dir.
pub fn service_name(identifier: &str, profile_dir: Option<&Path>) -> Result<String, String> {
    let valid = !identifier.is_empty()
        && identifier
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    match (valid, profile_dir) {
        (false, _) => Err(format!("{identifier} is no name a service can take")),
        (true, None) => Ok(format!("{identifier}.server")),
        (true, Some(dir)) => Ok(format!("{identifier}.{}.server", dir_hash(dir))),
    }
}

/// The first 12 hex digits of the dir's absolute path's sha256.
fn dir_hash(dir: &Path) -> String {
    use sha2::{Digest as _, Sha256};
    let abs = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    Sha256::digest(abs.as_os_str().as_encoded_bytes())
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Manager {
    Systemd,
    Launchd,
    TaskScheduler,
}

impl Manager {
    pub const fn this_platform() -> Self {
        if cfg!(target_os = "macos") {
            Self::Launchd
        } else if cfg!(windows) {
            Self::TaskScheduler
        } else {
            Self::Systemd
        }
    }
}

/// What a command run for the service manager returned: `Err` carries why it couldn't run
/// or what it said when it failed.
pub type Run = fn(&str, &[&str]) -> Result<(), String>;

fn run_command(program: &str, args: &[&str]) -> Result<(), String> {
    command_output(program, args).map(drop)
}

/// What the command wrote to stdout, or why it failed.
fn command_output(program: &str, args: &[&str]) -> Result<String, String> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|e| format!("{program}: {e}"))?;
    match out.status.success() {
        true => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        false => Err(format!(
            "{program} {} failed ({}): {}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// This process's user's SID, for the task's `UserId`. `%USERDOMAIN%\%USERNAME%` would not
/// do: under sshd a local account's `USERDOMAIN` is `WORKGROUP`, which names no account.
fn windows_user_sid() -> Result<String, String> {
    let csv = command_output("whoami", &["/user", "/fo", "csv", "/nh"])?;
    csv.trim()
        .rsplit(',')
        .next()
        .map(|field| field.trim_matches('"'))
        .filter(|sid| sid.starts_with("S-1-"))
        .map(str::to_string)
        .ok_or_else(|| format!("whoami gave no SID: {}", csv.trim()))
}

fn system_root() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

/// Where autostart is turned on or off: the service manager and where its definitions live.
#[derive(Clone, Debug)]
pub struct Autostart {
    manager: Manager,
    /// `service_name`'s answer for this launch's profile.
    service: Result<String, String>,
    /// systemd's user unit dir, or `~/Library/LaunchAgents`; unused on Windows.
    definitions: PathBuf,
    /// `%SystemRoot%`, for the Windows definition.
    system_root: PathBuf,
    run: Run,
}

/// Where this machine's autostart stands, for Settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    On,
    /// `server_left`: the server the service started still runs, since stopping it could end
    /// an agent's turn. Nothing starts it again once it exits; `Hosts` stops it if it is idle.
    Off {
        server_left: bool,
    },
    /// It is on, but the service couldn't be installed; the reason.
    Unavailable(String),
    /// A host's service is installed but starts only when the person logs in there: a macOS
    /// host, or a Linux host that couldn't turn on lingering. `remedy` is the command that
    /// would make it start at boot.
    AtLogin {
        remedy: Option<String>,
    },
}

impl Autostart {
    /// This platform's service manager, unless this launch must not install one: a debug
    /// build, whose kept server is a dev build, or a run with `HYPRLAYER_NO_AUTOSTART` set.
    pub fn for_launch(identifier: &str, profile_dir: Option<&Path>) -> Option<Self> {
        if cfg!(debug_assertions) || std::env::var_os(DISABLE_ENV).is_some() {
            return None;
        }
        let manager = Manager::this_platform();
        let definitions = match manager {
            Manager::Launchd => dirs::home_dir()?.join("Library/LaunchAgents"),
            Manager::TaskScheduler => PathBuf::new(),
            Manager::Systemd => dirs::config_dir()?.join("systemd/user"),
        };
        Some(Self {
            manager,
            service: service_name(identifier, profile_dir),
            definitions,
            system_root: system_root(),
            run: run_command,
        })
    }

    pub fn manager(&self) -> Manager {
        self.manager
    }

    /// Installs or removes this machine's service to match `on`. `point` writes the launcher's
    /// first target once the launcher exists. Installing never starts a server (the service runs
    /// at the next login). Removing never stops one: a server the service started keeps running
    /// with nothing to start it again, since only the server itself can tell whether an agent
    /// is mid-turn (`shutdown_when_idle`).
    pub fn apply(&self, paths: &AppPaths, on: bool, point: impl FnOnce(&Path)) -> Status {
        static APPLYING: Mutex<()> = Mutex::new(());
        let _one_at_a_time = APPLYING.lock().unwrap_or_else(PoisonError::into_inner);
        let done = match on {
            true => self.install(paths, point).map(|()| Status::On),
            false => self
                .remove(&paths.data)
                .map(|server_left| Status::Off { server_left }),
        };
        done.unwrap_or_else(|e| {
            log::warn!("autostart for this machine's server: {e}");
            match on {
                true => Status::Unavailable(e),
                false => Status::Off { server_left: false },
            }
        })
    }

    fn install(&self, paths: &AppPaths, point: impl FnOnce(&Path)) -> Result<(), String> {
        let name = self.service.clone()?;
        let launcher = launcher(&paths.data);
        let target_file = dir(&paths.data).join(TARGET);
        let script = match self.manager {
            Manager::TaskScheduler => render_cmd_launcher(paths, &target_file)?,
            manager => render_sh_launcher(paths, &target_file, manager)?,
        };
        write_if_changed(&launcher, &script).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| e.to_string())?;
        }
        point(&paths.data);
        if target(&paths.data).is_none() {
            return Err("there is no server to start yet".into());
        }
        let launcher = plain(&launcher)?;
        match self.manager {
            Manager::Systemd => self.install_unit(&name, launcher),
            Manager::Launchd => {
                let plist = render_launchd_plist(&name, &[launcher], &["Aqua"]);
                write_if_changed(&self.definitions.join(format!("{name}.plist")), &plist)
                    .map(drop)
                    .map_err(|e| e.to_string())
            }
            Manager::TaskScheduler => self.install_task(&name, &paths.data, launcher),
        }?;
        write_if_changed(&dir(&paths.data).join(NAME), &name)
            .map(drop)
            .map_err(|e| e.to_string())
    }

    fn task_exists(&self, name: &str) -> bool {
        (self.run)("schtasks", &["/Query", "/TN", name]).is_ok()
    }

    /// Registers the task when its definition changed or it is gone, then takes away the
    /// `Run` value an older install wrote, so the server isn't started twice at login.
    fn install_task(&self, name: &str, app_data_dir: &Path, launcher: &str) -> Result<(), String> {
        let user = windows_user_sid()?;
        let xml = render_scheduled_task(&user, &self.system_root, Path::new(launcher))?;
        let xml_file = dir(app_data_dir).join(TASK_XML);
        let changed = write_if_changed(&xml_file, utf16_file(&xml)).map_err(|e| e.to_string())?;
        if changed || !self.task_exists(name) {
            let xml_path = plain(&xml_file)?;
            (self.run)(
                "schtasks",
                &["/Create", "/TN", name, "/XML", xml_path, "/F"],
            )
            .inspect_err(|_| {
                let _ = std::fs::remove_file(&xml_file);
            })?;
        }
        let run_written = dir(app_data_dir).join(RUN_WRITTEN);
        if run_written.exists() {
            if let Err(e) = (self.run)("reg", &["delete", RUN_KEY, "/v", name, "/f"]) {
                log::warn!("could not remove the old Run value {name}: {e}");
            }
            std::fs::remove_file(run_written).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn unit_path(&self, name: &str) -> PathBuf {
        self.definitions.join(format!("{name}.service"))
    }

    fn install_unit(&self, name: &str, launcher: &str) -> Result<(), String> {
        let unit = render_systemd_unit(
            "Hyprlayer server, started at login",
            &systemd_exec(&[launcher])?,
        )?;
        let unit_file = format!("{name}.service");
        let wanted = self
            .definitions
            .join("default.target.wants")
            .join(&unit_file);
        let written = write_if_changed(&self.unit_path(name), &unit).map_err(|e| e.to_string())?;
        if written {
            (self.run)("systemctl", &["--user", "daemon-reload"]).map_err(no_systemd)?;
        }
        if written || !wanted.exists() {
            (self.run)("systemctl", &["--user", "enable", &unit_file]).map_err(no_systemd)?;
        }
        Ok(())
    }

    /// Returns whether the server the service started still runs. On Windows deleting the task
    /// leaves its server running too, but nothing there reports it.
    fn remove(&self, app_data_dir: &Path) -> Result<bool, String> {
        let name = self.service.clone()?;
        let server_left = match self.manager {
            Manager::Systemd => {
                let unit = self.unit_path(&name);
                if unit.exists() {
                    let unit_file = format!("{name}.service");
                    if let Err(e) = (self.run)("systemctl", &["--user", "disable", &unit_file]) {
                        log::warn!("could not disable {unit_file}: {e}");
                    }
                    std::fs::remove_file(&unit).map_err(|e| e.to_string())?;
                    let _ = (self.run)("systemctl", &["--user", "daemon-reload"]);
                }
                systemd_main_pid(&name).is_some()
            }
            Manager::Launchd => {
                // `bootout` stops a running job, so only a job with nothing running is unloaded
                // now; a later `remove` unloads one whose server has since exited.
                let running = match launchd_job(&name) {
                    Some((_, Some(_))) => true,
                    Some((job, None)) => {
                        if let Err(e) = (self.run)("launchctl", &["bootout", &job]) {
                            log::info!("could not unload {job}: {e}");
                        }
                        false
                    }
                    None => false,
                };
                match std::fs::remove_file(self.definitions.join(format!("{name}.plist"))) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
                    _ => running,
                }
            }
            Manager::TaskScheduler => {
                if self.task_exists(&name) {
                    (self.run)("schtasks", &["/Delete", "/TN", &name, "/F"])?;
                }
                if dir(app_data_dir).join(RUN_WRITTEN).exists() {
                    (self.run)("reg", &["delete", RUN_KEY, "/v", &name, "/f"])?;
                }
                false
            }
        };
        match std::fs::remove_dir_all(dir(app_data_dir)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(server_left),
        }
    }
}

fn no_systemd(e: String) -> String {
    format!("this machine's systemd user manager didn't take the service ({e})")
}
