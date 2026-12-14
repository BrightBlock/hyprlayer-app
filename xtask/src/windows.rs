//! The Windows hosts, over ssh: the native compile of the GPUI desktop and hyprlayer-server on the build host
//! (gpui's build script compiles its shaders with fxc.exe there), and the installer smoke test on the test
//! host. Their PowerShell halves, scripts/builders/windows/compile-native.ps1 and
//! scripts/builders/smoke/windows-host.ps1, run there; the release never starts, stops or logs in to a host.
//! sshd's shell on both is cmd.exe, started in %USERPROFILE%, which is also where scp's relative paths land.

use crate::cleanup::on_exit;
use crate::cmd::{Cmd, dry_run};
use crate::config::env;
use crate::files;
use crate::names::Names;
use crate::ui;
use anyhow::{Context, Result, bail};
use base64::Engine;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn need_host(var: &str) -> Result<String> {
    env(var).or_else(|| env("HL_WINDOWS_HOST")).with_context(|| {
        "HL_WINDOWS_HOST is unset: set it in ~/.config/hyprlayer-dev/hosts.env (see scripts/hosts.env.example) or the environment"
    })
}

/// The build host: HL_WIN_BUILD_HOST, else HL_WINDOWS_HOST.
pub fn build_host() -> Result<String> {
    need_host("HL_WIN_BUILD_HOST")
}

/// The smoke test's host: HYPRLAYER_WIN_TEST_HOST, else HL_WINDOWS_HOST.
pub fn test_host() -> Result<String> {
    need_host("HYPRLAYER_WIN_TEST_HOST")
}

/// Its own connection, never a shared ControlMaster one: keepalives come from whichever ssh opened the master,
/// and without them a proxy with an idle timeout (nc -w) drops the session while rustc works silently for minutes.
fn ssh(host: &str) -> Cmd {
    Cmd::new("ssh").args([
        "-o",
        "BatchMode=yes",
        "-o",
        "ServerAliveInterval=30",
        "-o",
        "ControlPath=none",
        host,
    ])
}

fn ssh_quick(host: &str) -> Cmd {
    Cmd::new("ssh").args([
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=20",
        "-o",
        "ControlPath=none",
        host,
    ])
}

fn scp() -> Cmd {
    Cmd::new("scp").args(["-q", "-o", "BatchMode=yes", "-o", "ControlPath=none"])
}

/// Whether `host` answers over ssh, within about 30 seconds.
pub fn reachable(host: &str) -> bool {
    ssh_quick(host).arg("echo ok").timeout(30).status()
}

/// The `SHA256 <hash> <file>` line compile-native.ps1 printed for `file`.
fn logged_sha(log: &str, file: &str) -> Option<String> {
    log.lines().find_map(|line| {
        let mut words = line.trim_end_matches('\r').split_whitespace();
        match (words.next(), words.next(), words.next()) {
            (Some("SHA256"), Some(hash), Some(f)) if f == file => Some(hash.to_string()),
            _ => None,
        }
    })
}

/// Compiles the desktop with `features` and the server from `tarball` on the build host and brings both exes
/// into `stage`. CARGO_BUILD_JOBS passes through. With the host unreachable it fails: nothing cross-compiles
/// instead.
pub fn compile(root: &Path, features: &str, tarball: &Path, stage: &Path) -> Result<()> {
    let host = build_host()?;
    if !dry_run() && !reachable(&host) {
        bail!(
            "the Windows build host {host} is unreachable over ssh. The Windows release compiles only there: start it, or point HL_WIN_BUILD_HOST at another (docs/RELEASING.md)"
        );
    }
    let jobs = env("CARGO_BUILD_JOBS").unwrap_or_default();
    // Both reach cmd.exe on the host unquoted.
    if !features
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_,/-".contains(c))
    {
        bail!("HYPRLAYER_DESKTOP_FEATURES has characters a feature list never has: {features}");
    }
    if !jobs.chars().all(|c| c.is_ascii_digit()) {
        bail!("CARGO_BUILD_JOBS is not a number: {jobs}");
    }
    // Each run has its own dir, so two runs never share a tarball or out\; they share only the warm target dir.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let id = format!("{secs}-{}", std::process::id());
    let remote = format!(r".cache\hl-run\release\{id}");
    let remote_scp = format!(".cache/hl-run/release/{id}");

    // Windows' sshd leaves the build running when this side stops, so a run that ends before its build finished
    // kills that build there. However it ends, its dir (pid file included) goes.
    let built = Arc::new(AtomicBool::new(false));
    let _cleanup = {
        let (host, remote, built) = (host.clone(), remote.clone(), built.clone());
        on_exit(
            "the Windows build host's run is stopped and removed",
            move || {
                let pid_file = format!(r"{remote}\build.pid");
                let kill = format!(
                    "(if exist {pid_file} for /f %p in ({pid_file}) do taskkill /T /F /PID %p) & "
                );
                let line = format!(
                    "{}if exist {remote} rmdir /s /q {remote}",
                    if built.load(Ordering::Relaxed) {
                        ""
                    } else {
                        kill.as_str()
                    }
                );
                let _ = ssh_quick(&host).arg(line).timeout(60).run();
            },
        )
    };

    ui::say(format!("sending the source to {host}"));
    ssh(&host).arg(format!("mkdir {remote}")).run()?;
    scp()
        .arg(tarball)
        .arg(format!("{host}:{remote_scp}/hyprlayer-src.tgz"))
        .run()?;
    scp()
        .arg(root.join("scripts/builders/windows/compile-native.ps1"))
        .arg(format!("{host}:{remote_scp}/compile-native.ps1"))
        .run()?;

    let args = match (features.is_empty(), jobs.is_empty()) {
        (true, true) => "-NoFeatures".to_string(),
        (true, false) => format!("-NoFeatures -Jobs {jobs}"),
        (false, true) => format!("-Features {features}"),
        (false, false) => format!("-Features {features} -Jobs {jobs}"),
    };
    let (compiled, log) = ssh(&host)
        .arg(format!(
            r"powershell -NoProfile -ExecutionPolicy Bypass -File {remote}\compile-native.ps1 {args}"
        ))
        .run_tee(None);
    compiled.with_context(|| format!("the native Windows compile failed on {host} (see above)"))?;
    built.store(true, Ordering::Relaxed);

    ui::say(format!("fetching the binaries from {host}"));
    ["hyprlayer-native.exe", "hyprlayer-server.exe"]
        .into_iter()
        .try_for_each(|exe| {
            let local = stage.join(exe);
            scp()
                .arg(format!("{host}:{remote_scp}/out/{exe}"))
                .arg(&local)
                .run()?;
            if dry_run() {
                return Ok(());
            }
            match logged_sha(&log, exe) {
                Some(want) if files::sha256(&local)? == want => {
                    println!("{want}  {exe}");
                    Ok(())
                }
                _ => bail!("{exe} arrived from {host} damaged or missing its checksum"),
            }
        })
}

/// Whether the test host is reachable and has neither Hyprlayer nor its server running, touching nothing.
pub fn smoke_check() -> Result<()> {
    let host = test_host()?;
    if !reachable(&host) {
        bail!("{host} unreachable over SSH: start it, or set HYPRLAYER_WIN_TEST_HOST");
    }
    let listed = ssh_quick(&host)
        .arg(r#"tasklist /NH | findstr /I /B /L "Hyprlayer.exe hyprlayer-server.exe""#)
        .timeout(60)
        .output()
        .with_context(|| format!("could not list processes on {host}"))?;
    match listed.status.code() {
        Some(0) => bail!("Hyprlayer or its server is running on {host}: quit both there first"),
        // findstr exits 1 when nothing matched; ssh's own failures are 255, a missing command's 127.
        Some(1) => Ok(()),
        _ => bail!(
            "could not list processes on {host} ({}): {}",
            listed.status,
            String::from_utf8_lossy(&listed.stderr).trim()
        ),
    }
}

/// Installs the desktop's `setup` on the test host, launches it in the logged-on session on a fresh profile,
/// uninstalls it, and puts back whatever install and profile were there. `publisher`, when given, is the
/// Authenticode certificate's name the installer must carry. Its report and screenshot go in `out`.
pub fn smoke(
    root: &Path,
    setup: &Path,
    server: &Path,
    publisher: Option<&str>,
    out: &Path,
) -> Result<()> {
    let host = test_host()?;
    if !dry_run() {
        if !setup.is_file() || !server.is_file() {
            bail!(
                "the smoke test needs {} and {}",
                setup.display(),
                server.display()
            );
        }
        if !reachable(&host) {
            bail!("{host} unreachable over SSH: start it, or set HYPRLAYER_WIN_TEST_HOST");
        }
        std::fs::create_dir_all(out)?;
    }
    // cmd.exe expands %VAR% on the host.
    let remote = r"%LOCALAPPDATA%\Temp\hl-smoke";
    let remote_scp = "AppData/Local/Temp/hl-smoke";
    // Base64, so no space, comma or ampersand in the name meets cmd.exe.
    let flags = format!(
        " -Desktop{}",
        publisher
            .map(|p| format!(
                " -PublisherB64 {}",
                base64::engine::general_purpose::STANDARD.encode(p)
            ))
            .unwrap_or_default()
    );
    let report = out.join("report.txt");
    if !dry_run() {
        files::write(&report, "")?;
    }
    let phase = |what: &str| -> Result<()> {
        ui::say(what.split_whitespace().next().unwrap_or(what));
        ssh(&host)
            .arg(format!(
                r"powershell -NoProfile -ExecutionPolicy Bypass -File {remote}\windows-host.ps1 -Phase {what}{flags}"
            ))
            .run_tee(Some(&report))
            .0
    };

    ssh(&host)
        .arg(format!("if not exist {remote} mkdir {remote}"))
        .run()?;
    // Before the first upload, so one that fails halfway leaves nothing. Until backup succeeds only the uploads
    // are ours; a backup a failed run left behind is not.
    let uploads = {
        let host = host.clone();
        on_exit("the smoke test's uploads are removed", move || {
            let _ = ssh_quick(&host)
                .arg(format!(
                    r"del /q {remote}\setup.exe {remote}\windows-host.ps1"
                ))
                .timeout(60)
                .run();
        })
    };
    scp()
        .arg(root.join("scripts/builders/smoke/windows-host.ps1"))
        .arg(format!("{host}:{remote_scp}/windows-host.ps1"))
        .run()?;
    scp()
        .arg(setup)
        .arg(format!("{host}:{remote_scp}/setup.exe"))
        .run()?;
    phase("backup")?;
    uploads.cancel();
    let identifier = Names::load(root)?.get("IDENTIFIER").to_string();
    let _restore = {
        let (host, report, flags) = (host.clone(), report.clone(), flags.clone());
        on_exit("the test host's previous install is restored", move || {
            restore(&host, remote, &flags, &identifier, &report)
        })
    };

    let server_sha = match dry_run() {
        true => "<sha256 of the server>".to_string(),
        false => files::sha256(server)?,
    };
    let install = phase(&format!(
        r"install -Setup {remote}\setup.exe -ServerSha {server_sha}"
    ));
    let launch = phase("launch");
    if !dry_run() {
        let _ = scp()
            .arg(format!("{host}:{remote_scp}/probe/screenshot.png"))
            .arg(out.join("screenshot.png"))
            .read();
    }
    let close = phase("close");
    let uninstall = phase("uninstall");
    let failed = [install, launch, close, uninstall]
        .iter()
        .any(Result::is_err);
    if failed {
        bail!("smoke test failed on {host}: see {}", report.display());
    }
    if dry_run() {
        return Ok(());
    }
    ui::ok(format!(
        "{} installs, launches, and uninstalls on {host}: {}",
        setup.file_name().unwrap_or_default().to_string_lossy(),
        out.display()
    ));
    Ok(())
}

/// Puts back the install and profile backup took. The backup holds the only copy of them, so it outlives a
/// failed restore.
fn restore(host: &str, remote: &str, flags: &str, identifier: &str, report: &Path) {
    let phase = |what: &str| {
        ssh(host)
            .arg(format!(
                r"powershell -NoProfile -ExecutionPolicy Bypass -File {remote}\windows-host.ps1 -Phase {what}{flags}"
            ))
            .run_tee(Some(report))
            .0
    };
    match phase("restore") {
        Ok(()) => {
            let _ = phase("cleanup");
            let _ = ssh_quick(host)
                .arg(format!("rmdir /s /q {remote}"))
                .timeout(60)
                .run();
        }
        Err(_) => ui::fail(format!(
            r"restore failed on {host}: the previous install and profile are in %LOCALAPPDATA%\hl-smoke-backup: move profile-roaming back to %APPDATA%\{identifier} and profile-local to %LOCALAPPDATA%\{identifier}"
        )),
    }
}
