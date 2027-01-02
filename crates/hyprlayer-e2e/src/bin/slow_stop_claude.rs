use std::fs::{self, OpenOptions};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

#[cfg(unix)]
static TERM_SEEN: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_term(_: libc::c_int) {
    TERM_SEEN.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
fn install_term_handler() {
    // SAFETY: `on_term` only performs an atomic store, which is async-signal-safe.
    unsafe {
        let mut act: libc::sigaction = std::mem::zeroed();
        act.sa_sigaction = on_term as *const () as usize;
        libc::sigemptyset(&mut act.sa_mask);
        act.sa_flags = 0;
        libc::sigaction(libc::SIGTERM, &act, std::ptr::null_mut());
    }
}

fn default_version() -> String {
    let version = hyprlayer_core::runtime::agent_control::inject::CLAUDE_HOOK_FAILURE_MIN
        .map(|part| part.to_string())
        .join(".");
    format!("{version} (Claude Code)\n")
}

fn main() {
    #[cfg(unix)]
    unsafe {
        // SAFETY: restoring default SIGPIPE handling prevents broken-pipe loops.
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--hold-stdout") {
        let gate = PathBuf::from(args.get(1).expect("gate path"));
        while !gate.exists() {
            std::thread::sleep(Duration::from_millis(50));
        }
        return;
    }
    if args.first().map(String::as_str) == Some("--version") {
        print!("{}", default_version());
        return;
    }

    let exe = std::env::current_exe().expect("stub path");
    let control = exe
        .parent()
        .and_then(Path::parent)
        .expect("sandbox root")
        .join("slow-stop-control");
    fs::create_dir_all(&control).expect("control dir");

    let mut sid = String::new();
    let mut resumed = false;
    let mut model = String::from("claude-e2e-default");
    let mut effort: Option<String> = None;
    let mut permission_mode: Option<String> = None;
    let mut system = String::new();
    let mut oneshot = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let mut next = || iter.next().cloned().unwrap_or_default();
        match arg.as_str() {
            "--session-id" => sid = next(),
            "--resume" => {
                sid = next();
                resumed = true;
            }
            "--model" => model = next(),
            "--effort" => effort = Some(next()),
            "--permission-mode" => permission_mode = Some(next()),
            "--system-prompt" => system = next(),
            "--output-format" => oneshot = next() == "json",
            _ => {}
        }
    }

    if oneshot {
        let mut buf = Vec::new();
        let _ = std::io::stdin().read_to_end(&mut buf);
        let result = if system.starts_with("You judge whether a coding goal is met") {
            let verdict = fs::read_to_string(control.join("evaluator"))
                .unwrap_or_else(|_| r#"{"met":true,"reason":"done"}"#.into());
            json!({
                "type": "result",
                "subtype": "success",
                "is_error": false,
                "result": verdict.trim(),
                "total_cost_usd": 0.01,
            })
        } else {
            json!({
                "type": "result",
                "subtype": "success",
                "is_error": false,
                "result": "Slow Stop E2E",
                "total_cost_usd": 0.01,
            })
        };
        println!("{result}");
        return;
    }

    let lock_path = control.join(format!("{sid}.lock"));
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .expect("open lock");
    let _held_lock = match lock_file.try_lock() {
        Ok(()) => Some(lock_file),
        Err(_) => {
            let _ = fs::write(control.join(format!("{sid}.overlap")), "overlap");
            None
        }
    };

    let env_lines: Vec<String> = std::env::vars()
        .filter(|(k, _)| k.starts_with("HYPRLAYER_"))
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    let _ = fs::write(control.join(format!("{sid}.env")), env_lines.join("\n"));

    let record = json!({
        "pid": std::process::id(),
        "model": model,
        "effort": effort,
        "permissionMode": permission_mode,
        "resumed": resumed,
        "argv": args.join(" "),
    });
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(control.join(format!("{sid}.launches.jsonl")))
    {
        let _ = writeln!(file, "{record}");
    }

    let out = Arc::new(Mutex::new(()));
    let emit = |out: &Arc<Mutex<()>>, value: &Value| {
        let _guard = out.lock().unwrap();
        let mut stdout = std::io::stdout().lock();
        let _ = writeln!(stdout, "{value}");
        let _ = stdout.flush();
    };

    #[cfg(unix)]
    {
        install_term_handler();
        let watch_control = control.clone();
        let watch_sid = sid.clone();
        let watch_out = out.clone();
        let watch_exe = exe.clone();
        std::thread::spawn(move || {
            loop {
                if TERM_SEEN.load(Ordering::SeqCst) {
                    if watch_control.join("hold_stdout").exists() {
                        let gate = watch_control.join("release_stdout");
                        let mut cmd = std::process::Command::new(&watch_exe);
                        cmd.arg("--hold-stdout")
                            .arg(&gate)
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::inherit())
                            .stderr(std::process::Stdio::null());
                        // SAFETY: setsid is async-signal-safe and detaches the stdout holder from the group.
                        unsafe {
                            use std::os::unix::process::CommandExt as _;
                            cmd.pre_exec(|| {
                                libc::setsid();
                                Ok(())
                            });
                        }
                        let _ = cmd.spawn();
                        let _ =
                            fs::write(watch_control.join(format!("{watch_sid}.term_seen")), "held");
                        loop {
                            std::thread::sleep(Duration::from_secs(60));
                        }
                    }
                    if watch_control.join("ignore_term").exists() {
                        let _ = fs::write(
                            watch_control.join(format!("{watch_sid}.term_seen")),
                            "ignored",
                        );
                        loop {
                            std::thread::sleep(Duration::from_secs(60));
                        }
                    }
                    if watch_control.join("final_words").exists() {
                        emit(
                            &watch_out,
                            &json!({
                                "type": "assistant",
                                "message": {
                                    "role": "assistant",
                                    "content": [{ "type": "text", "text": "FINAL_WORDS_BEFORE_EXIT" }]
                                },
                                "session_id": watch_sid,
                            }),
                        );
                    }
                    let delay_ms = fs::read_to_string(watch_control.join("delay_ms"))
                        .ok()
                        .and_then(|s| s.trim().parse::<u64>().ok())
                        .unwrap_or(0);
                    if delay_ms > 0 {
                        std::thread::sleep(Duration::from_millis(delay_ms));
                    }
                    std::process::exit(0);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
    }

    emit(
        &out,
        &json!({
            "type": "system",
            "subtype": "init",
            "session_id": sid,
            "model": model,
            "tools": [],
        }),
    );

    let mut turn = 0u64;
    let stdin = std::io::stdin();
    for line in stdin.lock().lines().map_while(Result::ok) {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match msg.get("type").and_then(Value::as_str) {
            Some("user") => {
                turn += 1;
                let text = extract_text(&msg);
                if text.contains("HOLD_TURN") {
                    let gate = control.join("release_turn");
                    while !gate.exists() {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
                if text.contains("GOAL_STEP") || text.contains("did not pass") {
                    let path = PathBuf::from("counter.txt");
                    let next = fs::read_to_string(&path)
                        .ok()
                        .and_then(|s| s.trim().parse::<u32>().ok())
                        .unwrap_or(0)
                        + 1;
                    let _ = fs::write(&path, next.to_string());
                    if let Ok(mut f) = OpenOptions::new().append(true).open("README.md") {
                        let _ = writeln!(f, "step {next}");
                    }
                }
                let eff = effort.as_deref().unwrap_or("none");
                let pm = permission_mode.as_deref().unwrap_or("none");
                let reply = format!("REPLY:{model}:{eff}:{pm}:{text}");
                emit(
                    &out,
                    &json!({
                        "type": "assistant",
                        "message": {
                            "role": "assistant",
                            "content": [{ "type": "text", "text": reply }]
                        },
                        "session_id": sid,
                    }),
                );
                emit(
                    &out,
                    &json!({
                        "type": "result",
                        "subtype": "success",
                        "is_error": false,
                        "result": reply,
                        "session_id": sid,
                        "num_turns": turn,
                        "total_cost_usd": 0.01,
                        "usage": {
                            "input_tokens": 1,
                            "output_tokens": 1,
                            "cache_read_input_tokens": 0,
                            "cache_creation_input_tokens": 0,
                        },
                    }),
                );
            }
            Some("control_request") => {
                if let Some(request_id) = msg.get("request_id").and_then(Value::as_str) {
                    emit(
                        &out,
                        &json!({
                            "type": "control_response",
                            "response": {
                                "subtype": "success",
                                "request_id": request_id,
                                "response": {},
                            },
                        }),
                    );
                }
            }
            _ => {}
        }
    }
}

fn extract_text(msg: &Value) -> String {
    if let Some(s) = msg.pointer("/message/content").and_then(Value::as_str) {
        return s.to_string();
    }
    msg.pointer("/message/content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}
