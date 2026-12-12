//! Starts this machine's server when the person logs in, through the platform's own service
//! manager: a systemd user unit on Linux, a LaunchAgent on macOS, the `Run` key on Windows.
//!
//! The service never runs a binary of its own choosing. It runs a launcher in the app's data
//! directory, `<app data dir>/server-autostart/start` (`start.cmd` on Windows), which runs the
//! binary named in `target` beside it. The desktop rewrites `target` with every swap record it
//! writes, every rollback and every kept server (`supervisor::point_autostart`), so whatever the
//! service starts, at boot or after a crash, is the server `server_to_start` would pick: an
//! update's target, the kept server it replaced once that target failed, never an older build.
//!
//! The service restarts only a server that died on a signal (`Restart=on-abnormal`, launchd's
//! `Crashed`). A swap stops the server cleanly, so the service never starts one mid-swap, and
//! a start that loses the profile lock to the desktop's own (`runtime_in_use`, exit 1) is not
//! retried.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::paths::AppPaths;

const DIR: &str = "server-autostart";
const TARGET: &str = "target";
/// In the app's config dir: the person turned autostart off.
const OFF: &str = "server-autostart-off";
const LAUNCHER: &str = if cfg!(windows) { "start.cmd" } else { "start" };
/// What the Windows definition last wrote to the registry, so it is rewritten only on change.
const RUN_WRITTEN: &str = "run";
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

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

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let part = path.with_extension("part");
    std::fs::write(&part, text)?;
    std::fs::rename(part, path)
}

/// Writes `text` at `path` unless it already holds it. Returns whether it wrote.
fn write_if_changed(path: &Path, text: &str) -> std::io::Result<bool> {
    if std::fs::read_to_string(path).is_ok_and(|held| held == text) {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_atomic(path, text)?;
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
/// target binary in place of the shell, so the service manager's signals reach the server.
pub fn render_sh_launcher(paths: &AppPaths, target_file: &Path) -> Result<String, String> {
    let env = env_pairs(paths)?
        .into_iter()
        .map(|(key, value)| format!("{key}={}; export {key}\n", sh_quote(value)))
        .collect::<String>();
    Ok(format!(
        "#!/bin/sh\n\
         # Written by Hyprlayer. It starts the server named in {target}, which Hyprlayer\n\
         # rewrites at each server update. Turn it off in Settings, Servers.\n\
         {env}exec \"$(cat {target})\" serve\n",
        target = sh_quote(plain(target_file)?),
    ))
}

/// The Windows launcher, run hidden through `conhost --headless`.
pub fn render_cmd_launcher(paths: &AppPaths, target_file: &Path) -> Result<String, String> {
    let env = env_pairs(paths)?
        .into_iter()
        .map(|(key, value)| format!("set \"{key}={value}\"\r\n"))
        .collect::<String>();
    Ok(format!(
        "@echo off\r\n\
         rem Written by Hyprlayer. It starts the server named in target, which Hyprlayer\r\n\
         rem rewrites at each server update. Turn it off in Settings, Servers.\r\n\
         {env}set /p bin=<\"{target}\"\r\n\
         \"%bin%\" serve\r\n",
        target = plain(target_file)?,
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

/// A LaunchAgent that starts `program` when the person logs in. `KeepAlive` restarts only a
/// crash; a `SuccessfulExit` key would also imply `RunAtLoad` and restart every failed start.
/// `sessions` is `Aqua` for a desktop login; a host reached over ssh adds `Background`.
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
         <key>KeepAlive</key>\n  <dict>\n    <key>Crashed</key>\n    <true/>\n  </dict>\n  \
         <key>LimitLoadToSessionType</key>\n  <array>\n{sessions}  </array>\n\
         </dict>\n\
         </plist>\n",
        label = xml_escape(label),
        program = strings(program),
        sessions = strings(sessions),
    )
}

/// The `Run` value: `conhost --headless` runs the console launcher with no window.
pub fn render_windows_run(system_root: &Path, launcher: &Path) -> Result<String, String> {
    let system32 = system_root.join("System32");
    Ok(format!(
        "\"{}\" --headless \"{}\" /d /c \"{}\"",
        plain(&system32.join("conhost.exe"))?,
        plain(&system32.join("cmd.exe"))?,
        plain(launcher)?,
    ))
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
    WindowsRun,
}

/// What a command run for the service manager returned: `Err` carries why it couldn't run
/// or what it said when it failed.
pub type Run = fn(&str, &[&str]) -> Result<(), String>;

fn run_command(program: &str, args: &[&str]) -> Result<(), String> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|e| format!("{program}: {e}"))?;
    match out.status.success() {
        true => Ok(()),
        false => Err(format!(
            "{program} {} failed ({}): {}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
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
    Off,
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
        let (manager, definitions) = if cfg!(target_os = "macos") {
            (
                Manager::Launchd,
                dirs::home_dir()?.join("Library/LaunchAgents"),
            )
        } else if cfg!(windows) {
            (Manager::WindowsRun, PathBuf::new())
        } else {
            (Manager::Systemd, dirs::config_dir()?.join("systemd/user"))
        };
        Some(Self {
            manager,
            service: service_name(identifier, profile_dir),
            definitions,
            system_root: system_root(),
            run: run_command,
        })
    }

    #[cfg(all(test, windows))]
    fn for_windows(identifier: &str) -> Self {
        Self {
            manager: Manager::WindowsRun,
            service: service_name(identifier, None),
            definitions: PathBuf::new(),
            system_root: system_root(),
            run: run_command,
        }
    }

    pub fn manager(&self) -> Manager {
        self.manager
    }

    /// Installs or removes this machine's service to match `on`. `point` writes the launcher's
    /// first target once the launcher exists. Never starts or stops a server: an installed
    /// service starts at the next login, and a removed one leaves the server running.
    pub fn apply(&self, paths: &AppPaths, on: bool, point: impl FnOnce(&Path)) -> Status {
        static APPLYING: Mutex<()> = Mutex::new(());
        let _one_at_a_time = APPLYING.lock().unwrap_or_else(PoisonError::into_inner);
        let done = match on {
            true => self.install(paths, point).map(|()| Status::On),
            false => self.remove(&paths.data).map(|()| Status::Off),
        };
        done.unwrap_or_else(|e| {
            log::warn!("autostart for this machine's server: {e}");
            match on {
                true => Status::Unavailable(e),
                false => Status::Off,
            }
        })
    }

    fn install(&self, paths: &AppPaths, point: impl FnOnce(&Path)) -> Result<(), String> {
        let name = self.service.clone()?;
        let launcher = launcher(&paths.data);
        let target_file = dir(&paths.data).join(TARGET);
        let script = match self.manager {
            Manager::WindowsRun => render_cmd_launcher(paths, &target_file)?,
            _ => render_sh_launcher(paths, &target_file)?,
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
            Manager::WindowsRun => {
                let value = render_windows_run(&self.system_root, Path::new(launcher))?;
                let written = dir(&paths.data).join(RUN_WRITTEN);
                if std::fs::read_to_string(&written).is_ok_and(|w| w == value) {
                    return Ok(());
                }
                (self.run)(
                    "reg",
                    &[
                        "add", RUN_KEY, "/v", &name, "/t", "REG_SZ", "/d", &value, "/f",
                    ],
                )?;
                std::fs::write(written, value).map_err(|e| e.to_string())
            }
        }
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

    fn remove(&self, app_data_dir: &Path) -> Result<(), String> {
        let name = self.service.clone()?;
        match self.manager {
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
            }
            Manager::Launchd => {
                match std::fs::remove_file(self.definitions.join(format!("{name}.plist"))) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
                    _ => {}
                }
            }
            Manager::WindowsRun => {
                if dir(app_data_dir).join(RUN_WRITTEN).exists() {
                    (self.run)("reg", &["delete", RUN_KEY, "/v", &name, "/f"])?;
                }
            }
        }
        match std::fs::remove_dir_all(dir(app_data_dir)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}

fn no_systemd(e: String) -> String {
    format!("this machine's systemd user manager didn't take the service ({e})")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Per thread: tests run in parallel, and `apply` runs its commands on the caller's thread.
    thread_local! {
        static RAN: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn record(program: &str, args: &[&str]) -> Result<(), String> {
        RAN.with_borrow_mut(|ran| ran.push(format!("{program} {}", args.join(" "))));
        Ok(())
    }

    fn ran() -> Vec<String> {
        RAN.with_borrow_mut(std::mem::take)
    }

    fn profile(root: &Path) -> AppPaths {
        AppPaths {
            config: root.join("config/ai.brightblock.hyprlayer"),
            data: root.join("data/ai.brightblock.hyprlayer"),
            log: root.join("logs/ai.brightblock.hyprlayer"),
        }
    }

    fn autostart(manager: Manager, root: &Path) -> Autostart {
        Autostart {
            manager,
            service: service_name("ai.brightblock.hyprlayer", None),
            definitions: root.join("definitions"),
            system_root: PathBuf::from(r"C:\Windows"),
            run: record,
        }
    }

    #[test]
    fn autostart_is_on_until_the_person_turns_it_off() {
        let dir = tempfile::tempdir().unwrap();
        assert!(enabled(dir.path()));
        set_enabled(dir.path(), false).unwrap();
        assert!(!enabled(dir.path()));
        set_enabled(dir.path(), true).unwrap();
        set_enabled(dir.path(), true).unwrap();
        assert!(enabled(dir.path()));
    }

    #[test]
    fn a_launcher_moves_only_once_installed() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        assert!(!point(data, Path::new("/kept/0.9.9/hyprlayer-server")).unwrap());
        assert!(!dir(data).exists());
        std::fs::create_dir_all(dir(data)).unwrap();
        std::fs::write(launcher(data), "").unwrap();
        assert!(point(data, Path::new("/kept/0.9.9/hyprlayer-server")).unwrap());
        assert!(!point(data, Path::new("/kept/0.9.9/hyprlayer-server")).unwrap());
        assert_eq!(
            target(data).unwrap(),
            PathBuf::from("/kept/0.9.9/hyprlayer-server")
        );
    }

    #[test]
    fn the_unix_launcher_carries_the_profile_and_execs_the_target() {
        let paths = AppPaths {
            config: "/home/o'neil/.config/ai.brightblock.hyprlayer".into(),
            data: "/home/o'neil/.local/share/ai.brightblock.hyprlayer".into(),
            log: "/home/o'neil/.local/share/ai.brightblock.hyprlayer/logs".into(),
        };
        let script = render_sh_launcher(
            &paths,
            Path::new("/home/o'neil/.local/share/ai.brightblock.hyprlayer/server-autostart/target"),
        )
        .unwrap();
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains(
            r"HYPRLAYER_APP_DATA_DIR='/home/o'\''neil/.local/share/ai.brightblock.hyprlayer'; export HYPRLAYER_APP_DATA_DIR"
        ));
        assert!(script.contains("HYPRLAYER_APP_LOG_DIR="));
        assert!(script.ends_with(
            "exec \"$(cat '/home/o'\\''neil/.local/share/ai.brightblock.hyprlayer/server-autostart/target')\" serve\n"
        ));
    }

    #[test]
    fn the_windows_launcher_reads_its_target_and_runs_hidden() {
        let paths = AppPaths {
            config: r"C:\Users\Jo Ann\AppData\Roaming\ai.brightblock.hyprlayer".into(),
            data: r"C:\Users\Jo Ann\AppData\Roaming\ai.brightblock.hyprlayer".into(),
            log: r"C:\Users\Jo Ann\AppData\Local\ai.brightblock.hyprlayer\logs".into(),
        };
        let script =
            render_cmd_launcher(&paths, Path::new(r"C:\data\server-autostart\target")).unwrap();
        assert!(script.contains("set \"HYPRLAYER_APP_DATA_DIR=C:\\Users\\Jo Ann\\AppData\\Roaming\\ai.brightblock.hyprlayer\"\r\n"));
        assert!(script.ends_with(
            "set /p bin=<\"C:\\data\\server-autostart\\target\"\r\n\"%bin%\" serve\r\n"
        ));
        let run = render_windows_run(
            Path::new(r"C:\Windows"),
            Path::new(r"C:\data\server-autostart\start.cmd"),
        )
        .unwrap();
        assert_eq!(
            run,
            format!(
                r#""C:\Windows{s}System32{s}conhost.exe" --headless "C:\Windows{s}System32{s}cmd.exe" /d /c "C:\data\server-autostart\start.cmd""#,
                s = std::path::MAIN_SEPARATOR
            )
        );
    }

    #[test]
    fn the_unit_restarts_only_a_crash_and_quotes_what_systemd_expands() {
        let unit = render_systemd_unit(
            "Hyprlayer server",
            &systemd_exec(&["/home/a b/100%/$x/start"]).unwrap(),
        )
        .unwrap();
        assert!(unit.contains("ExecStart=\"/home/a b/100%%/$$x/start\"\n"));
        assert!(unit.contains("Restart=on-abnormal\n"));
        assert!(!unit.contains("Restart=on-failure"));
        assert!(unit.contains("WantedBy=default.target\n"));
        assert!(render_systemd_unit("x\n[Service]", "/a").is_err());
        assert!(systemd_exec(&["/a\n"]).is_err());
    }

    /// The desktop's unit and a headless host's packaged one can both be enabled for one
    /// profile. Both start at login; the profile lock lets one serve and the other exit 1
    /// (`runtime_in_use`). Neither may restart that exit, or it retries every few seconds.
    #[test]
    fn every_service_restarts_only_a_crash_so_the_one_that_loses_the_lock_stays_stopped() {
        let packaged_unit = include_str!("../../../../packaging/systemd/hyprlayer-server.service");
        let packaged_plist =
            include_str!("../../../../packaging/launchd/ai.brightblock.hyprlayer.server.plist");
        let desktop_unit = render_systemd_unit("x", "\"/a\"").unwrap();
        let desktop_plist = render_launchd_plist("x", &["/a"], &["Aqua"]);
        for unit in [packaged_unit, desktop_unit.as_str()] {
            let restart: Vec<&str> = unit.lines().filter(|l| l.starts_with("Restart=")).collect();
            assert_eq!(restart, ["Restart=on-abnormal"]);
        }
        for plist in [packaged_plist, desktop_plist.as_str()] {
            assert!(plist.contains("<key>Crashed</key>"));
            assert!(!plist.contains("SuccessfulExit"));
            assert!(plist.contains("<key>RunAtLoad</key>\n  <true/>"));
        }
    }

    #[test]
    fn the_plist_runs_at_load_and_keeps_alive_only_on_a_crash() {
        let plist = render_launchd_plist(
            "ai.brightblock.hyprlayer.server",
            &["/Users/a&b/start"],
            &["Aqua", "Background"],
        );
        assert!(plist.contains("<key>RunAtLoad</key>\n  <true/>"));
        assert!(plist.contains("<key>Crashed</key>\n    <true/>"));
        assert!(!plist.contains("SuccessfulExit"));
        assert!(plist.contains("<string>/Users/a&amp;b/start</string>"));
        assert!(plist.contains("<string>Aqua</string>\n    <string>Background</string>"));
    }

    fn install(manager: Manager, root: &Path) -> (Autostart, AppPaths, Status) {
        let autostart = autostart(manager, root);
        let paths = profile(root);
        let status = autostart.apply(&paths, true, |data| {
            point(data, Path::new("/kept/0.9.9/hyprlayer-server")).unwrap();
        });
        (autostart, paths, status)
    }

    #[test]
    fn systemd_enables_the_unit_once_and_disables_it_without_stopping_anything() {
        let _ = ran();
        let root = tempfile::tempdir().unwrap();
        let (autostart, paths, status) = install(Manager::Systemd, root.path());
        assert_eq!(status, Status::On);
        let unit = root
            .path()
            .join("definitions/ai.brightblock.hyprlayer.server.service");
        assert!(std::fs::read_to_string(&unit).unwrap().contains(&format!(
            "ExecStart={}",
            systemd_quote(plain(&launcher(&paths.data)).unwrap())
        )));
        assert_eq!(
            ran(),
            [
                "systemctl --user daemon-reload",
                "systemctl --user enable ai.brightblock.hyprlayer.server.service"
            ]
        );
        assert!(installed(&paths.data));

        let wants = root.path().join("definitions/default.target.wants");
        std::fs::create_dir_all(&wants).unwrap();
        std::fs::write(wants.join("ai.brightblock.hyprlayer.server.service"), "").unwrap();
        assert_eq!(autostart.apply(&paths, true, |_| {}), Status::On);
        assert!(ran().is_empty(), "an unchanged, enabled unit runs nothing");

        assert_eq!(autostart.apply(&paths, false, |_| {}), Status::Off);
        assert_eq!(
            ran(),
            [
                "systemctl --user disable ai.brightblock.hyprlayer.server.service",
                "systemctl --user daemon-reload"
            ]
        );
        assert!(!unit.exists());
        assert!(!installed(&paths.data));
    }

    #[test]
    fn the_default_profile_keeps_its_service_name() {
        assert_eq!(
            service_name("ai.brightblock.hyprlayer", None).unwrap(),
            "ai.brightblock.hyprlayer.server"
        );
        assert!(service_name("a b", None).is_err());
    }

    /// Every `--profile-dir` profile keeps its data in `<dir>/data`, often under one identifier.
    #[test]
    fn two_profile_dirs_install_two_services() {
        let _ = ran();
        let root = tempfile::tempdir().unwrap();
        let id = "ai.brightblock.hyprlayer.dev";
        let units: Vec<PathBuf> = ["one", "two"]
            .iter()
            .map(|name| {
                let dir = root.path().join(name);
                let autostart = Autostart {
                    service: service_name(id, Some(&dir)),
                    ..autostart(Manager::Systemd, root.path())
                };
                let paths = AppPaths {
                    config: dir.join("config"),
                    data: dir.join("data"),
                    log: dir.join("logs"),
                };
                let status = autostart.apply(&paths, true, |data| {
                    point(data, Path::new("/kept/0.9.9/hyprlayer-server")).unwrap();
                });
                assert_eq!(status, Status::On);
                autostart.unit_path(&autostart.service.clone().unwrap())
            })
            .collect();
        assert_ne!(units[0], units[1]);
        assert!(units.iter().all(|unit| unit.exists()));
        let name = units[0].file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with(&format!("{id}.")) && name.ends_with(".server.service"));
        assert_eq!(
            service_name(id, Some(&root.path().join("one"))),
            service_name(id, Some(&root.path().join("one"))),
            "a profile's name holds from launch to launch"
        );
    }

    #[test]
    fn launchd_writes_the_agent_without_loading_it() {
        let _ = ran();
        let root = tempfile::tempdir().unwrap();
        let (autostart, paths, status) = install(Manager::Launchd, root.path());
        assert_eq!(status, Status::On);
        let plist = root
            .path()
            .join("definitions/ai.brightblock.hyprlayer.server.plist");
        assert!(std::fs::read_to_string(&plist)
            .unwrap()
            .contains("<string>Aqua</string>"));
        assert!(ran().is_empty());
        assert_eq!(autostart.apply(&paths, false, |_| {}), Status::Off);
        assert!(!plist.exists());
    }

    /// By hand on a Windows test host, never in a suite: it writes an `HKCU\…\Run` value for a
    /// throwaway profile under `HYPRLAYER_AUTOSTART_LIVE_ROOT` and starts
    /// `HYPRLAYER_AUTOSTART_LIVE_SERVER` exactly as a login would. `…_LIVE_PHASE` is `install`
    /// (install, check the value, start and stop the server, leave it installed), `remove`, or
    /// unset for both.
    #[cfg(windows)]
    #[test]
    #[ignore = "writes HKCU Run and starts a server"]
    fn windows_run_key_live() {
        use std::os::windows::process::CommandExt as _;
        let var = |key: &str| std::env::var_os(key).map(PathBuf::from);
        let root = var("HYPRLAYER_AUTOSTART_LIVE_ROOT").expect("HYPRLAYER_AUTOSTART_LIVE_ROOT");
        let server =
            var("HYPRLAYER_AUTOSTART_LIVE_SERVER").expect("HYPRLAYER_AUTOSTART_LIVE_SERVER");
        let phase = std::env::var("HYPRLAYER_AUTOSTART_LIVE_PHASE").unwrap_or_default();
        let paths = AppPaths {
            config: root.join("config").join("hyprlayer-autostart-live"),
            data: root.join("data").join("hyprlayer-autostart-live"),
            log: root.join("logs").join("hyprlayer-autostart-live"),
        };
        let autostart = Autostart::for_windows("hyprlayer-autostart-live");
        let name = autostart.service.clone().unwrap();
        let query = || {
            std::process::Command::new("reg")
                .args(["query", RUN_KEY, "/v", &name])
                .output()
                .unwrap()
        };
        let server_says = |verb: &str| {
            std::process::Command::new(&server)
                .arg(verb)
                .env("HYPRLAYER_APP_CONFIG_DIR", &paths.config)
                .env("HYPRLAYER_APP_DATA_DIR", &paths.data)
                .env(hyprlayer_server::logging::LOG_DIR_ENV, &paths.log)
                .status()
                .unwrap()
                .success()
        };
        if phase != "remove" {
            for dir in [&paths.config, &paths.data, &paths.log] {
                std::fs::create_dir_all(dir).unwrap();
            }
            let status = autostart.apply(&paths, true, |data| {
                point(data, &server).unwrap();
            });
            assert_eq!(status, Status::On);
            let value = render_windows_run(&autostart.system_root, &launcher(&paths.data)).unwrap();
            let listed = String::from_utf8_lossy(&query().stdout).into_owned();
            println!("reg query:\n{listed}");
            assert!(listed.contains("REG_SZ"), "{listed}");
            assert!(listed.contains(&value), "{listed}");

            // What a login runs, as Explorer runs it: `start` launches the GUI-subsystem conhost
            // with no std handles. Handles of ours, even NUL, would be the headless console's
            // terminal, and it closes with them.
            let started = std::process::Command::new("cmd")
                .raw_arg(format!("/d /c start \"\" {value}"))
                .status()
                .unwrap();
            assert!(started.success());
            let answers = |want: bool| {
                (0..120).any(|_| {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    server_says("status") == want
                })
            };
            assert!(
                answers(true),
                "the server the Run value starts never answered"
            );
            assert!(server_says("stop"));
            assert!(answers(false), "the server outlived its stop");
        }
        if phase != "install" {
            assert_eq!(autostart.apply(&paths, false, |_| {}), Status::Off);
            assert!(!query().status.success(), "the Run value is gone");
            assert!(!installed(&paths.data));
        }
    }

    #[test]
    fn nothing_is_installed_before_there_is_a_server_to_start() {
        let root = tempfile::tempdir().unwrap();
        let autostart = autostart(Manager::Launchd, root.path());
        let paths = profile(root.path());
        let status = autostart.apply(&paths, true, |_| {});
        assert!(matches!(status, Status::Unavailable(_)));
        assert!(!root.path().join("definitions").exists());
    }
}
