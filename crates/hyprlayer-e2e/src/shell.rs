//! Lines for the shell the server runs scripts and goal checks under: sh, or PowerShell on Windows.

use std::path::Path;

/// `path` as one quoted word.
pub fn quote(path: impl AsRef<Path>) -> String {
    let path = path.as_ref().display().to_string();
    match cfg!(windows) {
        true => format!("'{}'", path.replace('\'', "''")),
        false => format!("'{}'", path.replace('\'', "'\\''")),
    }
}

/// Fails unless `path` is a file.
pub fn file_exists(path: impl AsRef<Path>) -> String {
    match cfg!(windows) {
        true => format!(
            "if (-not (Test-Path -LiteralPath {} -PathType Leaf)) {{ exit 1 }}",
            quote(path)
        ),
        false => format!("test -f {}", quote(path)),
    }
}

/// Creates `path`, empty.
pub fn touch(path: impl AsRef<Path>) -> String {
    match cfg!(windows) {
        true => format!(
            "New-Item -ItemType File -Force -Path {} | Out-Null",
            quote(path)
        ),
        false => format!("touch {}", quote(path)),
    }
}

/// Fails unless the number in `path` is at least `min`, printing it first.
pub fn counter_at_least(path: impl AsRef<Path>, min: u32) -> String {
    match cfg!(windows) {
        true => format!(
            "$c = [int](Get-Content -Raw -LiteralPath {}); \"counter is $c\"; if ($c -lt {min}) {{ exit 1 }}",
            quote(path)
        ),
        false => format!(
            "c=$(cat {}); echo \"counter is $c\"; test \"$c\" -ge {min}",
            quote(path)
        ),
    }
}

/// Waits `secs` seconds.
pub fn sleep(secs: u32) -> String {
    match cfg!(windows) {
        true => format!("Start-Sleep -Seconds {secs}"),
        false => format!("sleep {secs}"),
    }
}

pub fn alive(pid: u32) -> bool {
    match cfg!(windows) {
        true => std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))),
        false => std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success()),
    }
}

pub fn force_kill(pid: u32) {
    let _ = match cfg!(windows) {
        true => std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .output(),
        false => std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .output(),
    };
}
