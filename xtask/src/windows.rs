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
    idle_check(&test_host()?)
}

fn encoded(script: &str) -> String {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(utf16)
}

const IDLE_PROBE: &str = r#"
$ProgressPreference = 'SilentlyContinue'
$ErrorActionPreference = 'Stop'
$lock = Join-Path $env:USERPROFILE '.cache\hyprlayer-release-gate.lock'
if (Test-Path -LiteralPath $lock) {
  try { [IO.File]::Open($lock, 'Open', 'Read', 'Read').Dispose() }
  catch [IO.IOException] {
    "held: $(Get-Content -LiteralPath $lock -ErrorAction SilentlyContinue)"
    exit 0
  }
}
$found = @(Get-CimInstance Win32_Process -Filter "Name='Hyprlayer.exe' OR Name='hyprlayer-server.exe'")
if ($found) {
  "running: $(@($found | ForEach-Object {
    $path = if ($_.ExecutablePath) { $_.ExecutablePath } else { 'path unreadable' }
    "$($_.Name) pid $($_.ProcessId) ($path)"
  }) -join ', ')"
} else { 'idle' }
"#;

pub fn idle_check(host: &str) -> Result<()> {
    if !reachable(host) {
        bail!("{host} unreachable over SSH: start it, or set HYPRLAYER_WIN_TEST_HOST");
    }
    let probed = ssh_quick(host)
        .arg(format!(
            "powershell -NoProfile -EncodedCommand {}",
            encoded(IDLE_PROBE)
        ))
        .timeout(60)
        .output()
        .with_context(|| format!("could not check that {host} is idle"))?;
    let answer = String::from_utf8_lossy(&probed.stdout);
    let answer = answer.trim();
    match (
        answer.strip_prefix("held:"),
        answer.strip_prefix("running:"),
    ) {
        (Some(holder), _) => bail!(
            "another E2E run holds {host} ({}): wait for it to finish, then re-run",
            holder.trim()
        ),
        (_, Some(found)) => bail!(
            "Hyprlayer or its server is running on {host}, outside any E2E run: {}. Quit it there first",
            found.trim()
        ),
        _ if probed.status.success() && answer == "idle" => Ok(()),
        _ => bail!(
            "could not check that {host} is idle ({}): {answer} {}",
            probed.status,
            String::from_utf8_lossy(&probed.stderr).trim()
        ),
    }
}

pub const LOW_DISK: i32 = 76;

const E2E_ROOT: &str = r".cache\hl-run\e2e";

// WHY: a short hash keeps the target dir's paths under Windows' 260-character limit.
fn run_key(checkout: &Path) -> String {
    use sha2::Digest;
    let name = checkout.file_name().unwrap_or_default().to_string_lossy();
    let hash = sha2::Sha256::digest(name.as_bytes());
    hash.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

fn e2e_dir(root: &Path) -> String {
    format!(r"{E2E_ROOT}\{}", run_key(root))
}

fn live_keys(root: &Path) -> Result<String> {
    let listed = Cmd::new("git")
        .arg("-C")
        .arg(root)
        .args(["worktree", "list", "--porcelain"])
        .read()?;
    let entries: Vec<(&Path, bool)> = listed
        .split("\n\n")
        .filter_map(|block| {
            let path = block.lines().find_map(|l| l.strip_prefix("worktree "))?;
            let prunable = block.lines().any(|l| l.starts_with("prunable"));
            Some((Path::new(path), prunable))
        })
        .collect();
    // WHY: hyprlayer archives a worktree by moving it to `<repo>/archived-contexts/<same name>`, so it keeps its run key.
    let archived = entries
        .first()
        .map(|(main, _)| main.join("archived-contexts"));
    let keys: Vec<String> = entries
        .iter()
        .filter(|(path, prunable)| {
            !prunable && !archived.as_ref().is_some_and(|dir| path.starts_with(dir))
        })
        .map(|(path, _)| run_key(path))
        .collect();
    match keys.is_empty() {
        true => bail!("git worktree list named no worktree in {}", root.display()),
        false => Ok(keys.join("\n") + "\n"),
    }
}

fn number_env(var: &str, default: u32) -> Result<u32> {
    env(var).map_or(Ok(default), |v| {
        v.parse()
            .with_context(|| format!("{var} is not a whole number: {v}"))
    })
}

fn max_age_days() -> Result<u32> {
    number_env("HYPRLAYER_E2E_WINDOWS_MAX_AGE_DAYS", 3)
}

fn min_free_gb() -> Result<u32> {
    number_env("HYPRLAYER_E2E_WINDOWS_MIN_FREE_GB", 40)
}

pub fn e2e(
    root: &Path,
    legs: &[Vec<String>],
    filtered: bool,
    log: &std::fs::File,
    reports: &Path,
) -> Result<i32> {
    let host = test_host()?;
    let (max_age, min_free) = (max_age_days()?, min_free_gb()?);
    if !dry_run() {
        idle_check(&host)?;
    }
    let work = e2e_dir(root);
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let run = format!(r"{work}\run-{secs}-{}", std::process::id());
    let run_scp = run.replace('\\', "/");

    let listed = Cmd::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-co", "--exclude-standard", "-z"])
        .read()?;
    let list: String = listed
        .split('\0')
        .filter(|f| !f.is_empty() && std::fs::symlink_metadata(root.join(f)).is_ok())
        .fold(String::new(), |acc, f| acc + f + "\0");
    let scratch = std::env::temp_dir().join(format!("hyprlayer-win-e2e-{}", std::process::id()));
    let (list_file, tree, keep) = (
        scratch.join("files"),
        scratch.join("tree.tgz"),
        scratch.join("keep.txt"),
    );
    std::fs::create_dir_all(&scratch)?;
    let _removes = {
        let scratch = scratch.clone();
        on_exit(format!("{} is removed", scratch.display()), move || {
            let _ = std::fs::remove_dir_all(&scratch);
        })
    };
    files::write(&list_file, &list)?;
    files::write(&keep, &live_keys(root)?)?;
    Cmd::new("tar")
        .arg("-czf")
        .arg(&tree)
        .arg("-C")
        .arg(root)
        .args(["--null", "-T"])
        .arg(&list_file)
        .env("COPYFILE_DISABLE", "1")
        .run()?;

    // WHY: Windows' sshd leaves the run going when its client goes away, and ssh's exit code does not say which ended first.
    let launched = Arc::new(AtomicBool::new(false));
    let _cleanup = {
        let (host, run, launched) = (host.clone(), run.clone(), launched.clone());
        let log = log.try_clone()?;
        on_exit(
            "the Windows test host was asked to stop its E2E run",
            move || {
                if !dry_run() {
                    stop_run(&host, &run, launched.load(Ordering::SeqCst), &log);
                }
            },
        )
    };
    ssh(&host)
        .arg(format!(r"mkdir %USERPROFILE%\{run}"))
        .run_logged(log)?;
    scp()
        .arg(&tree)
        .arg(format!("{host}:{run_scp}/tree.tgz"))
        .run_logged(log)?;
    scp()
        .arg(root.join("scripts/builders/windows/e2e.ps1"))
        .arg(root.join(PRUNE_SCRIPT))
        .arg(&keep)
        .arg(format!("{host}:{run_scp}/"))
        .run_logged(log)?;
    let threads = env("HYPRLAYER_E2E_WINDOWS_THREADS").unwrap_or_else(|| "4".into());
    if !threads.chars().all(|c| c.is_ascii_digit()) {
        bail!("HYPRLAYER_E2E_WINDOWS_THREADS is not a number: {threads}");
    }
    let capped: Vec<Vec<String>> = legs
        .iter()
        .map(
            |leg| match crate::e2e::select::gives(leg, &["--test-threads", "--jobs", "-j"]) {
                true => leg.clone(),
                false => leg
                    .iter()
                    .take(2)
                    .cloned()
                    .chain(["--test-threads".to_string(), threads.clone()])
                    .chain(leg.iter().skip(2).cloned())
                    .collect(),
            },
        )
        .collect();
    let spec = serde_json::json!({ "legs": capped }).to_string();
    launched.store(true, Ordering::SeqCst);
    let code = ssh(&host)
        .arg(format!(
            r"powershell -NoProfile -ExecutionPolicy Bypass -File %USERPROFILE%\{run}\e2e.ps1 -Work %USERPROFILE%\{work} -Run %USERPROFILE%\{run} -MaxAgeDays {max_age} -MinFreeGB {min_free} -LegsB64 {}{}",
            base64::engine::general_purpose::STANDARD.encode(spec),
            if filtered { " -Filtered" } else { "" }
        ))
        .stdin(Vec::new())
        .forward_signals()
        .code_logged(log)?;
    if !matches!(code, 0 | 1 | 4) {
        return Ok(code);
    }
    let packed = scratch.join("reports.tgz");
    let fetched = scp()
        .arg(format!("{host}:{run_scp}/reports.tgz"))
        .arg(&packed)
        .run_logged(log)
        .and_then(|()| {
            if !dry_run() {
                std::fs::create_dir_all(reports)?;
            }
            Cmd::new("tar")
                .arg("-xzf")
                .arg(&packed)
                .arg("-C")
                .arg(reports)
                .run_logged(log)
        });
    crate::platforms::with_reports(code, fetched)
}

const PRUNE_SCRIPT: &str = "scripts/builders/windows/prune-e2e.ps1";

pub fn prune(root: &Path, list: bool) -> Result<i32> {
    crate::config::load_hosts();
    let host = test_host()?;
    let max_age = max_age_days()?;
    if !dry_run() && !reachable(&host) {
        bail!("{host} unreachable over SSH: start it, or set HYPRLAYER_WIN_TEST_HOST");
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let work = format!(r".cache\hl-run\prune-{secs}-{}", std::process::id());
    let scratch = std::env::temp_dir().join(format!("hyprlayer-win-prune-{}", std::process::id()));
    std::fs::create_dir_all(&scratch)?;
    let _removes = {
        let scratch = scratch.clone();
        on_exit(format!("{} is removed", scratch.display()), move || {
            let _ = std::fs::remove_dir_all(&scratch);
        })
    };
    let keep = scratch.join("keep.txt");
    files::write(&keep, &live_keys(root)?)?;
    let _cleanup = {
        let (host, work) = (host.clone(), work.clone());
        on_exit(format!("{work} is removed on {host}"), move || {
            if !dry_run() {
                let _ = ssh_quick(&host)
                    .arg(format!(r"rmdir /s /q %USERPROFILE%\{work}"))
                    .timeout(60)
                    .status();
            }
        })
    };
    ssh_quick(&host)
        .arg(format!(r"mkdir %USERPROFILE%\{work}"))
        .run()?;
    scp()
        .arg(root.join(PRUNE_SCRIPT))
        .arg(&keep)
        .arg(format!("{host}:{}/", work.replace('\\', "/")))
        .run()?;
    ssh(&host)
        .arg(format!(
            r"powershell -NoProfile -ExecutionPolicy Bypass -File %USERPROFILE%\{work}\prune-e2e.ps1 -Root %USERPROFILE%\{E2E_ROOT} -KeepFile %USERPROFILE%\{work}\keep.txt -MaxAgeDays {max_age} {}",
            if list { "-List" } else { "-TakeLock" }
        ))
        .stdin(Vec::new())
        .code()
}

const STOP_RUN: &str = r#"
$ProgressPreference = 'SilentlyContinue'
$run = Join-Path $env:USERPROFILE '{run}'
function Runner { @(Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -and $_.CommandLine.Contains('{run}\e2e.ps1') }) }
$answer = 'ended already'
$deadline = (Get-Date).AddSeconds(45)
do {
  Runner | ForEach-Object { $answer = 'stopped'; taskkill /T /F /PID $_.ProcessId 2>&1 | Out-Null }
  if (Test-Path -LiteralPath $run) { Remove-Item -Recurse -Force -LiteralPath $run -ErrorAction SilentlyContinue }
  Start-Sleep -Milliseconds 500
  $left = (Test-Path -LiteralPath $run) -or (Runner)
} while ($left -and (Get-Date) -lt $deadline)
if ($left) { "still there: $run"; exit 1 }
$answer
"#;

fn stop_run(host: &str, run: &str, launched: bool, mut log: &std::fs::File) {
    use std::io::Write;
    let ask = || -> Result<String> {
        let out = ssh_quick(host)
            .args(["powershell", "-NoProfile", "-EncodedCommand"])
            .arg(encoded(&STOP_RUN.replace("{run}", run)))
            .stdin(Vec::new())
            .timeout(90)
            .output()?;
        let answer = String::from_utf8_lossy(&out.stdout).trim().to_string();
        match out.status.success() {
            true => Ok(answer),
            false => bail!(
                "{}: {answer} {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        }
    };
    let answer = (1..if launched { 4 } else { 1 }).fold(ask(), |answer, _| {
        answer.or_else(|_| {
            std::thread::sleep(std::time::Duration::from_secs(5));
            ask()
        })
    });
    let _ = writeln!(log, "stopping the run on the host: {answer:?}");
    match answer {
        Ok(answer) if answer == "ended already" => {}
        Ok(answer) if answer == "stopped" => {
            ui::ok(format!("the E2E run on {host} is stopped"));
        }
        Ok(answer) => ui::fail(format!(
            "could not confirm that the E2E run on {host} stopped (it answered {answer:?}): it may still hold that host's gate lock"
        )),
        Err(e) if launched => ui::fail(format!(
            "could not stop the E2E run on {host} ({e:#}): it may still be running and hold that host's gate lock"
        )),
        Err(_) => {}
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
