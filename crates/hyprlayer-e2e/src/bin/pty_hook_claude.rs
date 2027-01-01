//! A PTY agent for the board and Lead scenarios that runs their injected Claude hooks.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

/// Put ConPTY's input into raw VT mode so bracketed paste (`\x1b[200~…\x1b[201~`) and `\n` reach stdin verbatim.
#[cfg(windows)]
fn enable_vt_input() {
    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(nStdHandle: u32) -> *mut core::ffi::c_void;
        fn SetConsoleMode(hConsoleHandle: *mut core::ffi::c_void, dwMode: u32) -> i32;
    }
    // SAFETY: GetStdHandle takes a plain u32 and returns a handle the process owns, or null or
    // INVALID_HANDLE_VALUE; it touches no memory of ours.
    let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if !handle.is_null() && handle as isize != -1 {
        // SAFETY: `handle` is the live stdin handle just checked, and the mode is a plain u32.
        unsafe { SetConsoleMode(handle, ENABLE_VIRTUAL_TERMINAL_INPUT) };
    }
}

#[cfg(not(windows))]
fn enable_vt_input() {}

fn read_lines(
    mut reader: impl Read,
    mut on_line: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    let mut buf = [0u8; 4096];
    let mut line = Vec::new();
    let mut skip_lf = false;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            if !line.is_empty() {
                on_line(&String::from_utf8_lossy(&line))?;
            }
            return Ok(());
        }
        for &byte in &buf[..n] {
            if skip_lf && byte == b'\n' {
                skip_lf = false;
                continue;
            }
            skip_lf = false;
            match byte {
                b'\r' => {
                    skip_lf = true;
                    on_line(&String::from_utf8_lossy(&line))?;
                    line.clear();
                }
                b'\n' => {
                    on_line(&String::from_utf8_lossy(&line))?;
                    line.clear();
                }
                _ => line.push(byte),
            }
        }
    }
}

fn main() -> io::Result<()> {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args.first().map(String::as_str) == Some("--version") {
        let exe = std::env::current_exe()?;
        let ver_file = exe
            .parent()
            .and_then(Path::parent)
            .map(|root| root.join("agent-control").join("pty-claude-version"));
        let version = ver_file
            .and_then(|p| fs::read_to_string(p).ok())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "2.1.358 (Claude Code)\n".into());
        print!("{version}");
        return Ok(());
    }
    enable_vt_input();
    let mut args = raw_args.iter();
    let mut settings = Value::Null;
    let mut session = String::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--settings" => {
                let path = args.next().expect("settings path");
                settings = serde_json::from_slice(&fs::read(path)?)?;
            }
            "--session-id" | "--resume" => session = args.next().expect("session id").clone(),
            _ => {}
        }
    }

    let exe = std::env::current_exe()?;
    let terminal = std::env::var("HYPRLAYER_TERMINAL_ID").expect("terminal identity");
    let logs = exe
        .parent()
        .and_then(Path::parent)
        .expect("sandbox root")
        .join("agent-control")
        .join(terminal);
    fs::create_dir_all(&logs)?;
    fs::write(
        logs.join("argv.json"),
        serde_json::to_vec(&raw_args).expect("serialize argv"),
    )?;

    let hooks_log = logs.join("hooks.log");
    let log_exit = move |event: &str, status: std::process::ExitStatus| -> io::Result<()> {
        writeln!(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&hooks_log)?,
            "{event} exit={}",
            status.code().unwrap_or(-1)
        )
    };
    // WHY: hyprlayer holds a PermissionRequest hook open until a spawner decides, so waiting on it here would freeze the stub.
    let hook = |event: &str, mut payload: Value| -> io::Result<()> {
        let Some(command) = settings["hooks"][event][0]["hooks"][0]["command"].as_str() else {
            return Ok(());
        };
        let program = command
            .strip_suffix(&format!(" hook claude {event}"))
            .and_then(|s| s.strip_prefix('\''))
            .and_then(|s| s.strip_suffix('\''))
            .expect("quoted hook executable");
        payload["session_id"] = json!(session);
        payload["hook_event_name"] = json!(event);
        let mut child = Command::new(program.replace("'\\''", "'"))
            .args(["hook", "claude", event])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        serde_json::to_writer(child.stdin.take().expect("hook stdin"), &payload)?;
        if event == "PermissionRequest" {
            let log_exit = log_exit.clone();
            std::thread::spawn(move || {
                let status = child.wait().expect("held hook");
                log_exit("PermissionRequest", status).expect("hooks.log");
            });
            return Ok(());
        }
        let status = child.wait()?;
        log_exit(event, status)?;
        assert!(status.success(), "{event} failed: {status}");
        Ok(())
    };

    let paint_ready = || {
        let rule = "────────────────────────────────────────";
        print!("\x1b[2J\x1b[H\r\n{rule}\r\n❯\r\n{rule}\r\n");
        io::stdout().flush()
    };
    paint_ready()?;
    hook("SessionStart", json!({"source": "startup"}))?;
    let mut input_log = fs::File::create(logs.join("stdin.log"))?;
    read_lines(io::stdin().lock(), |line| {
        writeln!(input_log, "{line}")?;
        match line.trim() {
            "hold" => hook("UserPromptSubmit", json!({}))?,
            "fail" => hook(
                "StopFailure",
                json!({"error": "authentication_failed", "error_details": "Login expired"}),
            )?,
            "ask" => {
                print!(
                    "\x1b[2J\x1b[H Bash command\r\n echo e2e\r\n\r\n Do you want to proceed?\r\n ❯ 1. Yes\r\n   2. No\r\n"
                );
                io::stdout().flush()?;
                hook(
                    "PermissionRequest",
                    json!({"tool_name": "Bash", "tool_input": {"command": "echo e2e"}}),
                )?;
            }
            call if call.starts_with("call ") => {
                hook("PreToolUse", serde_json::from_str(&call["call ".len()..])?)?
            }
            face if face.starts_with("face ") => {
                let mut words = face.splitn(4, ' ').skip(1);
                let engine = words.next().expect("an engine");
                let (event, payload) = words
                    .next()
                    .zip(words.next())
                    .expect("an event and its payload");
                let ctl = std::env::var("HYPRLAYER_CTL").expect("the hook executable");
                let mut child = Command::new(ctl)
                    .args(["hook", engine, event])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .spawn()?;
                child
                    .stdin
                    .take()
                    .expect("hook stdin")
                    .write_all(payload.as_bytes())?;
                assert!(child.wait()?.success(), "{event} failed");
            }
            "end" => hook("SessionEnd", json!({"reason": "other"}))?,
            _ => paint_ready()?,
        }
        Ok(())
    })?;
    Ok(())
}
