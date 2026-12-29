use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, Lines, StdinLock, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

// WHY: measured on claude 2.1.358: it appends each row under the row it follows, `--resume` goes on from
// the last one, `--resume-session-at` from the one named (and exits when that is unknown or older than the
// last summary, before it answers a control request), and a live rewind takes only the newest turn and is written
// nowhere.
struct Claude {
    session: String,
    file: PathBuf,
    memory: Vec<Value>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--version") {
        println!("2.1.358 (Claude Code)");
        return;
    }
    let after = |flag: &str| {
        let at = args.iter().position(|arg| arg == flag)?;
        args.get(at + 1).cloned()
    };
    let resumed = after("--resume");
    let Some(session) = resumed.clone().or_else(|| after("--session-id")) else {
        return;
    };
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let projects = PathBuf::from(home.expect("the sandbox's home")).join(".claude/projects/stub");
    std::fs::create_dir_all(&projects).expect("the projects dir");
    let file = projects.join(format!("{session}.jsonl"));
    let memory = match (resumed.is_some(), file.exists()) {
        (true, true) => remembered(&file, after("--resume-session-at")),
        (true, false) => fail("No conversation found with that session ID"),
        (false, true) => fail("Error: that session ID is already in use."),
        (false, false) => Vec::new(),
    };
    let mut claude = Claude {
        session,
        file,
        memory,
    };
    let mut lines = std::io::stdin().lock().lines();
    while let Some(line) = next(&mut lines) {
        match text(&line, "/type") {
            "user" => claude.turn(&line, &mut lines),
            "control_request" => claude.control(&line, 0),
            _ => {}
        }
    }
}

fn next(lines: &mut Lines<StdinLock<'_>>) -> Option<Value> {
    lines
        .map_while(Result::ok)
        .find_map(|line| serde_json::from_str(&line).ok())
}

fn fail(why: &str) -> ! {
    eprintln!("{why}");
    std::process::exit(1)
}

#[cfg(unix)]
fn close_stdout() {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // SAFETY: this process writes nothing to stdout from here on.
    drop(unsafe { OwnedFd::from_raw_fd(std::io::stdout().as_raw_fd()) });
}

#[cfg(windows)]
fn close_stdout() {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    // SAFETY: this process writes nothing to stdout from here on.
    drop(unsafe { OwnedHandle::from_raw_handle(std::io::stdout().as_raw_handle()) });
}

fn text<'a>(value: &'a Value, at: &str) -> &'a str {
    value
        .pointer(at)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn remembered(file: &Path, at: Option<String>) -> Vec<Value> {
    let rows: Vec<Value> = std::fs::read_to_string(file)
        .expect("read the transcript")
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let by_id: HashMap<&str, &Value> = rows.iter().map(|row| (text(row, "/uuid"), row)).collect();
    let mut memory = Vec::new();
    let mut row = rows.last();
    while let Some(found) = row {
        memory.insert(0, found.clone());
        row = by_id.get(text(found, "/parentUuid")).copied();
    }
    let exe = std::env::current_exe().expect("the stub's own path");
    let root = exe.parent().and_then(Path::parent);
    let Some(at) = at else {
        let closed = root.and_then(|root| File::open(root.join("rewind-claude.closes")).ok());
        if closed.is_some_and(|closed| closed.try_lock_shared().is_err()) {
            let root = root.expect("the sandbox root");
            std::fs::write(root.join("rewind-claude.overlaps"), "").expect("say so");
        }
        return memory;
    };
    if let Some(closes) = root.and_then(|root| File::open(root.join("rewind-claude.closes")).ok()) {
        closes
            .lock()
            .expect("hold the file until this process ends");
        close_stdout();
        std::thread::sleep(Duration::from_secs(3));
        fail("ended after its stdout");
    }
    if root.is_some_and(|root| root.join("rewind-claude.silent").exists()) {
        std::thread::sleep(Duration::from_secs(8));
        fail("stopped with nothing said");
    }
    if root.is_some_and(|root| root.join("rewind-claude.refuses").exists()) {
        fail("No message found with that message.uuid");
    }
    match memory.iter().position(|row| text(row, "/uuid") == at) {
        Some(last) => memory[..=last].to_vec(),
        None => fail("No message found with that message.uuid"),
    }
}

fn said(row: &Value) -> Option<&str> {
    let is_user = text(row, "/type") == "user" && row["isCompactSummary"] != true;
    is_user.then(|| text(row, "/message/content"))
}

impl Claude {
    fn emit(&self, mut event: Value) {
        event["session_id"] = json!(self.session);
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{event}");
        let _ = out.flush();
    }

    fn rows(&self) -> usize {
        let kept = std::fs::read_to_string(&self.file).unwrap_or_default();
        kept.lines().count()
    }

    fn write(&mut self, mut row: Value) {
        if row.get("uuid").is_none() {
            row["uuid"] = json!(format!("row-{}", self.rows()));
        }
        let parent = self.memory.last().map(|last| last["uuid"].clone());
        row["parentUuid"] = match said(&row).unwrap_or_default() {
            said if said.contains("NO_PARENT") => Value::Null,
            said if said.contains("LOST_PARENT") => json!("a-row-of-no-file"),
            _ => parent.unwrap_or(Value::Null),
        };
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.file)
            .expect("open the transcript");
        writeln!(file, "{row}").expect("write the transcript");
        self.memory.push(row);
    }

    fn turn(&mut self, message: &Value, lines: &mut Lines<StdinLock<'_>>) {
        let asked = match &message["message"]["content"] {
            Value::String(asked) => asked.clone(),
            blocks => text(blocks, "/0/text").to_string(),
        };
        let uuid = text(message, "/uuid").to_string();
        let earlier: Vec<&str> = self.memory.iter().filter_map(said).collect();
        let reply = format!("earlier=[{}]", earlier.join(", "));
        self.lifecycle(&uuid, "started");
        self.emit(
            json!({ "type": "system", "subtype": "init", "model": "claude-e2e", "tools": [] }),
        );
        self.write(json!({ "type": "user", "uuid": uuid, "message": { "role": "user", "content": asked } }));
        if asked == "/compact" {
            let before = self.memory.pop().map(|row| row["uuid"].clone());
            self.memory.clear();
            self.write(json!({ "type": "system", "subtype": "compact_boundary", "logicalParentUuid": before }));
            self.write(json!({ "type": "user", "isCompactSummary": true, "message": { "role": "user", "content": "a summary" } }));
        }
        let worked = asked.contains("WORKS_ON");
        if worked {
            self.work(lines);
        } else {
            self.emit(
                json!({ "type": "assistant", "message": { "role": "assistant",
                "content": [{ "type": "text", "text": reply }] } }),
            );
            self.write(json!({ "type": "assistant", "message": { "role": "assistant", "content": reply } }));
        }
        self.emit(json!({
            "type": "result",
            "subtype": if worked { "error_during_execution" } else { "success" },
            "is_error": worked,
            "terminal_reason": if worked { "aborted_streaming" } else { "completed" },
            "num_turns": 1,
            "total_cost_usd": 0,
            "usage": { "input_tokens": 1, "output_tokens": 1,
                "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0 },
        }));
        self.lifecycle(&uuid, "completed");
    }

    fn work(&mut self, lines: &mut Lines<StdinLock<'_>>) {
        let mut rewound = 0;
        while let Some(line) = next(lines) {
            if text(&line, "/type") != "control_request" {
                continue;
            }
            self.control(&line, rewound);
            match text(&line, "/request/subtype") {
                "interrupt" => return,
                "rewind_conversation" => rewound += 1,
                _ => {}
            }
        }
    }

    fn control(&mut self, line: &Value, rewound: usize) {
        let request = &line["request"];
        let answer = match text(request, "/subtype") {
            "set_permission_mode" => json!({ "mode": request["mode"] }),
            "cancel_async_message" => {
                let waited = text(request, "/message_uuid");
                self.lifecycle(waited, "cancelled");
                json!({ "cancelled": true })
            }
            "rewind_conversation" if rewound > 0 => {
                json!({ "rewound": false, "error": "commands queued" })
            }
            "rewind_conversation" => self.rewind(text(request, "/target_message_uuid")),
            _ => return,
        };
        self.emit(json!({ "type": "control_response", "response": {
            "subtype": "success", "request_id": line["request_id"], "response": answer } }));
    }

    fn rewind(&mut self, target: &str) -> Value {
        let newest = self.memory.iter().rposition(|row| said(row).is_some());
        match newest.filter(|at| text(&self.memory[*at], "/uuid") == target) {
            Some(0) => json!({ "rewound": false, "error": "no preceding assistant" }),
            Some(at) => {
                self.memory.truncate(at);
                json!({ "rewound": true })
            }
            None => json!({ "rewound": false, "error": "stale target" }),
        }
    }

    fn lifecycle(&self, uuid: &str, state: &str) {
        self.emit(json!({ "type": "command_lifecycle", "command_uuid": uuid, "state": state }));
    }
}
