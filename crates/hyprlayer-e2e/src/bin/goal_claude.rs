//! The stream-json claude stand-in for goal and composer scenarios, steered by control files in
//! `<its dir>/../goal-control`; `goal_stub` stages it and documents the controls. Every JSON line is
//! formatted by hand, byte for byte as the goldens recorded it.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const TRIP: &str = r#","terminal_reason":"budget_exhausted","errors":["Reached maximum budget"]"#;
const SPIN: Duration = Duration::from_millis(100);
const REMOTE_URL: &str = "https://claude.ai/code/session_e2e_lead";

/// The oldest claude a Lead may launch on, so every scenario's Lead starts unless it sets `version`.
fn default_version() -> String {
    let version = hyprlayer_core::runtime::agent_control::inject::CLAUDE_HOOK_FAILURE_MIN
        .map(|part| part.to_string())
        .join(".");
    format!("{version} (Claude Code)\n")
}

fn main() {
    #[cfg(unix)]
    unsafe {
        // Rust ignores SIGPIPE; a stub writing to a server that went away dies of it, as sh does.
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let exe = std::env::current_exe().expect("the stub's own path");
    let sandbox_root = exe
        .parent()
        .and_then(Path::parent)
        .expect("the sandbox root")
        .to_path_buf();
    let base = sandbox_root.join("goal-control");
    let stem = exe.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    if hyprlayer_e2e::launch_capture::is_enabled(&sandbox_root) && stem != "claude" {
        let _ = hyprlayer_e2e::launch_capture::begin_launch(&sandbox_root, stem, &args, None);
        return;
    }
    if args.first().is_some_and(|a| a == "--version") {
        print!(
            "{}",
            fs::read_to_string(base.join("version")).unwrap_or_else(|_| default_version())
        );
        return;
    }
    let mut launch = Launch::default();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let mut value = || rest.next().cloned().unwrap_or_default();
        match arg.as_str() {
            "--session-id" | "--resume" => launch.sid = value(),
            "--resume-session-at" => launch.resume_at = value(),
            "--max-budget-usd" => launch.budget = value(),
            "--system-prompt" => launch.system = value(),
            "--agents" => launch.agents = value(),
            "--append-system-prompt-file" => launch.append_prompt = value(),
            "--settings" => launch.settings = value(),
            "--mcp-config" => launch.mcp_config = value(),
            "--output-format" => {
                let fmt = value();
                launch.oneshot = fmt == "json";
                launch.stream_json = fmt == "stream-json";
            }
            _ => {}
        }
    }
    let mut stdin = std::io::stdin().lock();
    if launch.oneshot {
        let capture = hyprlayer_e2e::launch_capture::begin_launch(
            &sandbox_root,
            "claude-oneshot",
            &args,
            None,
        );
        oneshot(&base, &launch.system, capture.as_ref(), &mut stdin);
    }
    if !launch.stream_json && hyprlayer_e2e::launch_capture::is_enabled(&sandbox_root) {
        let _ = hyprlayer_e2e::launch_capture::begin_launch(
            &sandbox_root,
            "claude-terminal",
            &args,
            None,
        );
        return;
    }
    let capture = hyprlayer_e2e::launch_capture::begin_launch(&sandbox_root, "claude", &args, None);
    if !launch.resume_at.is_empty()
        && hyprlayer_e2e::launch_capture::has_flag(&sandbox_root, "claude-refuse-resume-at")
    {
        eprintln!("No message found with that message.uuid");
        std::process::exit(1);
    }
    Session::open(base, sandbox_root, launch, &args.join(" "), capture).run(&mut stdin);
}

#[derive(Default)]
struct Launch {
    sid: String,
    resume_at: String,
    budget: String,
    system: String,
    oneshot: bool,
    stream_json: bool,
    agents: String,
    append_prompt: String,
    settings: String,
    mcp_config: String,
}

fn oneshot(
    base: &Path,
    system: &str,
    capture: Option<&hyprlayer_e2e::launch_capture::LaunchHandle>,
    stdin: &mut impl BufRead,
) -> ! {
    let read_all = |stdin: &mut dyn BufRead| -> String {
        let mut buf = Vec::new();
        let _ = stdin.read_to_end(&mut buf);
        let text = String::from_utf8_lossy(&buf).into_owned();
        if let Some(handle) = capture {
            handle.record_message(&serde_json::json!({ "stdin": text }));
        }
        text
    };
    let answer = |text: &str, cost: &str| {
        let escaped = escape(text).replace('\n', "");
        emit(&format!(
            r#"{{"type":"result","subtype":"success","is_error":false,"result":"{escaped}","total_cost_usd":{cost}}}"#
        ));
    };
    let failed = r#"{"type":"result","subtype":"error_during_execution","is_error":true}"#;
    if system.starts_with("You name coding requests") {
        let _ = read_all(stdin);
        while base.join("hold-title").is_file() {
            std::thread::sleep(SPIN);
        }
        emit(r#"{"type":"result","subtype":"success","is_error":false,"result":"Goal E2E"}"#);
    } else if system.starts_with("You judge whether a coding goal is met") {
        let prompt = read_all(stdin);
        write_logged_prompt(base, "evaluator.log", &prompt);
        let verdict = read_trimmed(&base.join("evaluator"))
            .unwrap_or_else(|| r#"{"met":true,"reason":"looks done"}"#.into());
        answer(&verdict, "0.01");
    } else if system.starts_with("You recap a coding agent's last turn") {
        let prompt = read_all(stdin);
        write_logged_prompt(base, "recap.log", &prompt);
        answer("You asked for a count, and the counter is now 2.", "0.01");
    } else if system.starts_with("You condense plan-validation reports") {
        let _ = read_all(stdin);
        if base.join("hold-summary").is_file() {
            touch(&base.join("summary-held"));
            await_release(base);
        }
        match read_trimmed(&base.join("validation-summary")) {
            Some(summary) => answer(&summary, "0.01"),
            None => {
                emit(failed);
                std::process::exit(1);
            }
        }
    } else {
        let _ = read_all(stdin);
        emit(failed);
        std::process::exit(1);
    }
    std::process::exit(0);
}

fn write_logged_prompt(base: &Path, name: &str, prompt: &str) {
    fs::create_dir_all(base).expect("create the control dir");
    let mut bytes = prompt.as_bytes().to_vec();
    bytes.extend_from_slice(b"\n---\n");
    append(&base.join(name), &bytes);
}

struct Session {
    base: PathBuf,
    sandbox_root: PathBuf,
    cbase: PathBuf,
    dir: PathBuf,
    sid: String,
    cap: Option<i64>,
    cents: i64,
    turn: i64,
    tripped: bool,
    validate: bool,
    hooked: Cell<bool>,
    unread: RefCell<VecDeque<String>>,
    capture: Option<hyprlayer_e2e::launch_capture::LaunchHandle>,
    last_row_uuid: RefCell<Option<String>>,
}

impl Session {
    fn open(
        base: PathBuf,
        sandbox_root: PathBuf,
        launch: Launch,
        argv: &str,
        capture: Option<hyprlayer_e2e::launch_capture::LaunchHandle>,
    ) -> Self {
        let dir = base.join(&launch.sid);
        fs::create_dir_all(&dir).expect("create the session's control dir");
        fs::write(dir.join("pid"), format!("{}\n", std::process::id())).expect("record the pid");
        let line = format!("{}\n", argv.replace('\n', " "));
        append(&base.join("argv.log"), line.as_bytes());
        append(&dir.join("argv.log"), line.as_bytes());
        if let Ok(agents) = fs::read_to_string(&launch.agents) {
            append(
                &dir.join("agents.log"),
                format!("{}\n", agents.replace('\n', " ")).as_bytes(),
            );
        }
        if let Ok(prompt) = fs::read_to_string(&launch.append_prompt) {
            append(
                &dir.join("append-prompt.log"),
                format!("{}\n", prompt.replace('\n', "\\n")).as_bytes(),
            );
        }
        if !launch.settings.is_empty() {
            let content =
                fs::read_to_string(&launch.settings).unwrap_or_else(|_| launch.settings.clone());
            append(
                &dir.join("settings.log"),
                format!("{}\n", content.replace('\n', " ")).as_bytes(),
            );
        }
        if let Ok(mcp) = fs::read_to_string(&launch.mcp_config) {
            append(
                &dir.join("mcp.log"),
                format!("{}\n", mcp.replace('\n', " ")).as_bytes(),
            );
        }
        let display = std::env::var_os("DISPLAY").unwrap_or_default();
        let display = format!("DISPLAY={}\n", display.to_string_lossy());
        append(&dir.join("env.log"), display.as_bytes());
        fs::write(dir.join("agent-env"), agent_env()).expect("record the agent env");
        // awk's printf "%d" truncates, as `as` does.
        let cap = (!launch.budget.is_empty())
            .then(|| (launch.budget.parse::<f64>().unwrap_or(0.0) * 100.0 + 0.5) as i64);
        Self {
            cbase: base.clone(),
            base,
            sandbox_root,
            dir,
            sid: launch.sid,
            cap,
            cents: 0,
            turn: 0,
            tripped: false,
            validate: false,
            hooked: Cell::new(false),
            unread: RefCell::default(),
            capture,
            last_row_uuid: RefCell::new(None),
        }
    }

    /// The session's own control first, then the shared one: empty applies to every turn, a
    /// number to that turn alone.
    fn ctl(&self, name: &str) -> bool {
        [self.dir.join(name), self.cbase.join(name)]
            .iter()
            .find(|f| f.is_file())
            .and_then(|f| read_trimmed(f))
            .is_some_and(|want| want.is_empty() || want == self.turn.to_string())
    }

    fn setting(&self, name: &str) -> String {
        [self.dir.join(name), self.cbase.join(name)]
            .iter()
            .find(|f| f.is_file())
            .and_then(|f| fs::read_to_string(f).ok())
            .unwrap_or_default()
    }

    /// `usage` holds "<context tokens> <window>": the turn reports that fill and window.
    fn usage(&self) -> String {
        let Some((tokens, window)) = self.fill() else {
            return String::new();
        };
        emit(&format!(
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[],"usage":{{"input_tokens":{tokens},"output_tokens":1}}}},"session_id":"{}"}}"#,
            self.sid
        ));
        format!(r#","modelUsage":{{"claude-e2e":{{"contextWindow":{window}}}}}"#)
    }

    fn init(&self) {
        emit(&format!(
            r#"{{"type":"system","subtype":"init","session_id":"{}","model":"claude-e2e","tools":[]}}"#,
            self.sid
        ));
    }

    fn reply(&self, text: &str) {
        emit(&format!(
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"{text}"}}]}},"session_id":"{}"}}"#,
            self.sid
        ));
    }

    fn tool_use(&self, id: &str, name: &str, input: &str) {
        emit(&format!(
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"{id}","name":"{name}","input":{input}}}]}},"session_id":"{}"}}"#,
            self.sid
        ));
    }

    fn result(&self, subtype: &str, is_error: bool, turns: u32, extra: &str) {
        emit(&format!(
            r#"{{"type":"result","subtype":"{subtype}","is_error":{is_error},"result":"","session_id":"{}","num_turns":{turns},"total_cost_usd":{}.{:02}{extra}}}"#,
            self.sid,
            self.cents / 100,
            self.cents % 100
        ));
    }

    fn read_line(&self, stdin: &mut impl BufRead) -> Option<String> {
        let mut line = Vec::new();
        match stdin.read_until(b'\n', &mut line) {
            Ok(_) if line.last() == Some(&b'\n') => {}
            _ => return None,
        }
        append(&self.dir.join("stdin.log"), &line);
        line.pop();
        let text = String::from_utf8_lossy(&line).into_owned();
        if let Some(handle) = &self.capture
            && text.contains(r#""type":"control_request""#)
        {
            handle.record_line(&text);
        }
        Some(text)
    }

    fn submit(&self, prompt: &str, stdin: &mut impl BufRead) {
        // WHY: as 2.1.358, a command claude answers itself never reaches the hook.
        let answers_itself = ["/context", "/compact", "/cost", "/usage"].contains(&prompt);
        if !self.hooked.get() || answers_itself {
            return;
        }
        let prompt_json = serde_json::to_string(prompt).expect("encode prompt");
        emit(&format!(
            r#"{{"type":"control_request","request_id":"hook-{}","request":{{"subtype":"hook_callback","callback_id":"stopped","input":{{"prompt":{prompt_json}}}}}}}"#,
            self.turn,
        ));
        let answer = loop {
            match self.read_line(stdin) {
                Some(line) if line.contains(r#""request_id":"hook-"#) => break line,
                Some(line) => self.unread.borrow_mut().push_back(line),
                None => std::process::exit(0),
            }
        };
        let kind = match answer.contains("do not start or go on with the stopped work") {
            true => "reminded",
            false => "plain",
        };
        let first = prompt.lines().next().unwrap_or_default();
        append(
            &self.dir.join("hooks.log"),
            format!("{kind} {first}\n").as_bytes(),
        );
    }

    /// The next stdin line, logged as read; `None` at the end of stdin.
    fn read(&self, stdin: &mut impl BufRead) -> Option<String> {
        loop {
            let unread = self.unread.borrow_mut().pop_front();
            let line = unread.or_else(|| self.read_line(stdin))?;
            if line.contains(r#""subtype":"initialize""#) {
                self.hooked.set(true);
                continue;
            }
            if !line.contains(r#""subtype":"get_context_usage""#) {
                return Some(line);
            }
            self.context(&line);
        }
    }

    fn next(&self, stdin: &mut impl BufRead) -> Option<String> {
        while self.ctl("unread") {
            std::thread::sleep(SPIN);
        }
        self.read(stdin)
    }

    fn context(&self, line: &str) {
        if self.ctl("hold-context") {
            await_release(&self.base);
        }
        let context = self.setting("context").replace('\n', "");
        let answer = match (context.trim(), self.fill()) {
            ("", None) => r#""subtype":"error","error":"no context""#.to_string(),
            ("", Some((tokens, window))) => {
                let percent = (tokens * 100 + window / 2) / window;
                let free = window.saturating_sub(tokens);
                format!(
                    r#""subtype":"success","response":{{"categories":[{{"id":"messages","name":"Messages","tokens":{tokens},"kind":"used"}},{{"id":"free_space","name":"Free space","tokens":{free},"kind":"free"}}],"totalTokens":{tokens},"maxTokens":{window},"percentage":{percent}}}"#
                )
            }
            (context, _) => format!(r#""subtype":"success","response":{context}"#),
        };
        emit(&format!(
            r#"{{"type":"control_response","response":{{"request_id":"{}",{answer}}}}}"#,
            request_id(line)
        ));
    }

    fn switch_mode(&self, line: &str) {
        let mode = (line.split(r#""mode":""#).nth(1))
            .and_then(|rest| rest.split('"').next())
            .unwrap_or_default();
        let id = request_id(line);
        if !id.is_empty() {
            emit(&format!(
                r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{{"mode":"{mode}"}}}}}}"#,
            ));
        }
        emit(&format!(
            r#"{{"type":"system","subtype":"status","status":null,"permissionMode":"{mode}","session_id":"{}"}}"#,
            self.sid
        ));
    }

    fn write_transcript_turn(&self, line: &str, prompt: &str) {
        if !hyprlayer_e2e::launch_capture::has_flag(&self.sandbox_root, "claude-transcripts") {
            return;
        }
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        let Some(home) = home else { return };
        let projects = PathBuf::from(home).join(".claude/projects/stub");
        let _ = fs::create_dir_all(&projects);
        let file = projects.join(format!("{}.jsonl", self.sid));
        let parsed: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
        let uuid = parsed["uuid"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("row-u-{}", self.turn));
        let parent = self.last_row_uuid.borrow().clone().or_else(|| {
            fs::read_to_string(&file).ok().and_then(|raw| {
                raw.lines()
                    .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
                    .next_back()
                    .and_then(|v| v["uuid"].as_str().map(str::to_string))
            })
        });
        let user_row = serde_json::json!({
            "type": "user",
            "uuid": uuid,
            "parentUuid": parent,
            "message": { "role": "user", "content": prompt },
        });
        let reply_uuid = format!("row-a-{}-{}", self.turn, uuid);
        let asst_row = serde_json::json!({
            "type": "assistant",
            "uuid": reply_uuid,
            "parentUuid": uuid,
            "message": { "role": "assistant", "content": "ok" },
        });
        append(&file, format!("{user_row}\n{asst_row}\n").as_bytes());
        *self.last_row_uuid.borrow_mut() = Some(reply_uuid);
    }

    fn fill(&self) -> Option<(u64, u64)> {
        self.pair("usage")
    }

    fn pair(&self, name: &str) -> Option<(u64, u64)> {
        let setting = self.setting(name);
        let mut numbers = setting
            .split_whitespace()
            .filter_map(|w| w.parse::<u64>().ok());
        numbers.next().zip(numbers.next())
    }

    fn run(mut self, stdin: &mut impl BufRead) {
        if self.ctl("slow-exit") {
            exit_slowly_on_term();
        }
        if self.ctl("noinit") {
            drain(stdin);
            std::process::exit(0);
        }
        let boots = self.setting("slow-boot").trim().parse().unwrap_or(0);
        std::thread::sleep(Duration::from_millis(boots));
        self.init();
        while let Some(line) = self.next(stdin) {
            if line.contains(r#""subtype":"remote_control""#) {
                remote_control(&line);
                continue;
            }
            if line.contains(r#""subtype":"set_permission_mode""#) {
                self.switch_mode(&line);
                continue;
            }
            // An empty list keeps the app's fallback models; silence would hold the probe for 20 s.
            if line.contains(r#""subtype":"list_models""#) {
                // One stdout line per message, so a control written across lines is joined.
                let models = self.setting("models").replace('\n', "");
                let models = Some(models.trim())
                    .filter(|m| !m.is_empty())
                    .unwrap_or("[]");
                emit(&format!(
                    r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"hyprlayer-list-models","response":{{"models":{models}}}}}}}"#
                ));
                continue;
            }
            if !line.contains(r#""type":"user""#) {
                continue;
            }
            self.take_turn(&line, stdin);
        }
    }

    fn take_turn(&mut self, line: &str, stdin: &mut impl BufRead) {
        let turns_file = self.dir.join("turns");
        self.turn = read_number(&turns_file) + 1;
        fs::write(&turns_file, format!("{}\n", self.turn)).expect("count the turn");
        if self.turn == 1 && line.contains(r#""content":"/validate_plan"#) {
            self.validate = true;
            self.cbase = self.base.join("validate");
        }
        // The cap is sticky, as claude's is: a tripped process refuses every later turn at once.
        if self.tripped {
            return self.result("error_max_budget_usd", true, 1, TRIP);
        }
        echoed(line);
        if self.ctl("lifecycle") {
            lifecycle(line, "started");
        }
        let prompt = prompt_of(line);
        self.write_transcript_turn(line, &prompt);
        self.submit(&prompt, stdin);
        if self.ctl("hold") {
            await_release(&self.base);
        }
        if self.ctl("compacting") {
            self.compact();
        }
        let per = self.setting("cost");
        self.cents += per.trim_end_matches('\n').parse::<i64>().unwrap_or(40);
        if self.cap.is_some_and(|cap| self.cents > cap) {
            self.tripped = true;
            return self.result("error_max_budget_usd", true, 1, TRIP);
        }
        if self.ctl("slow") {
            return self.slow(stdin);
        }
        if self.ctl("cut-in") {
            return self.cut_in(line, stdin);
        }
        if self.ctl("queue") || self.ctl("queue-crash") || self.ctl("queue-drop") {
            return self.queue(line, stdin);
        }
        if self.ctl("fail-turn") {
            return self.result("error_during_execution", true, 1, "");
        }
        if self.ctl("crash-once") || self.ctl("crash") {
            emit(&format!(
                r#"{{"type":"stream_event","event":{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":"partial"}}}},"session_id":"{}","parent_tool_use_id":null}}"#,
                self.sid
            ));
            if self.ctl("crash-once") {
                let _ = fs::remove_file(self.dir.join("crash-once"));
                let _ = fs::remove_file(self.base.join("crash-once"));
            }
            std::process::exit(1);
        }
        self.ask(&prompt, stdin);
        self.script();
        if self.ctl("script-hold") {
            await_release(&self.base);
        }
        self.answer();
        self.tick_plan();
        let mut turns = 1;
        if self.ctl("stop-hook") {
            emit(&format!(
                r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"text","text":"Stop hook feedback:\nnot at target yet"}}]}},"isSynthetic":true,"session_id":"{}"}}"#,
                self.sid
            ));
            self.reply("still working");
            turns = 2;
        }
        let usage = self.usage();
        self.result("success", false, turns, &usage);
        self.ask_after_turn(&prompt, stdin);
        if self.ctl("crash-after") {
            std::process::exit(1);
        }
        if let Some((turn, lingers)) = self.pair("leaves")
            && i64::try_from(turn) == Ok(self.turn)
        {
            leave(lingers);
        }
        if self.ctl("bg-result") {
            std::thread::sleep(Duration::from_millis(500));
            self.result("success", false, 0, "");
        }
        if self.ctl("task-lands") {
            self.land_task(stdin);
        }
    }

    fn land_task(&self, stdin: &mut impl BufRead) {
        let sid = &self.sid;
        emit(&format!(
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"subagent done"}}]}},"parent_tool_use_id":"toolu-task","session_id":"{sid}"}}"#
        ));
        await_release(&self.base);
        emit(&format!(
            r#"{{"type":"system","subtype":"task_notification","task_id":"task-1","tool_use_id":"toolu-task","status":"completed","session_id":"{sid}"}}"#
        ));
        self.init();
        self.submit("<task-notification>", stdin);
        self.reply("the subagent is back");
        self.result("success", false, 1, "");
    }

    fn slow(&self, stdin: &mut impl BufRead) {
        self.reply("working");
        let with_lifecycle = self.ctl("lifecycle");
        loop {
            let Some(next) = self.read(stdin) else {
                if self.ctl("linger") {
                    std::thread::sleep(Duration::from_secs(120));
                }
                std::process::exit(0);
            };
            if with_lifecycle && next.contains(r#""type":"user""#) {
                lifecycle(&next, "queued");
                continue;
            }
            if with_lifecycle && next.contains(r#""subtype":"cancel_async_message""#) {
                let req_id = request_id(&next);
                let parsed: serde_json::Value = serde_json::from_str(&next).unwrap_or_default();
                let msg_uuid = parsed["request"]["message_uuid"]
                    .as_str()
                    .unwrap_or_default();
                emit(&format!(
                    r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{req_id}","response":{{"cancelled":true}}}}}}"#
                ));
                if !msg_uuid.is_empty() {
                    emit(&format!(
                        r#"{{"type":"command_lifecycle","command_uuid":"{msg_uuid}","state":"cancelled"}}"#
                    ));
                }
                continue;
            }
            if next.contains(r#""subtype":"interrupt""#) && !self.ctl("deaf") {
                break;
            }
        }
        if let Ok(lingers) = self.setting("exits-on-stop").trim().parse() {
            leave(lingers);
        }
        let lands = self.setting("slow-stop").trim().parse().unwrap_or(0);
        std::thread::sleep(Duration::from_millis(lands));
        emit(&format!(
            r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"text","text":"[Request interrupted by user]"}}]}},"session_id":"{}"}}"#,
            self.sid
        ));
        self.result(
            "success",
            false,
            1,
            r#","terminal_reason":"aborted_streaming""#,
        );
    }

    fn cut_in(&mut self, line: &str, stdin: &mut impl BufRead) {
        lifecycle(line, "started");
        self.reply("working");
        let next = self.read_past(stdin, r#""type":"user""#);
        lifecycle(&next, "queued");
        self.read_past(stdin, r#""subtype":"interrupt""#);
        self.result(
            "error_during_execution",
            true,
            1,
            r#","terminal_reason":"aborted_streaming""#,
        );
        lifecycle(line, "cancelled");
        lifecycle(&next, "started");
        self.init();
        self.take_turn(&next, stdin);
        lifecycle(&next, "completed");
    }

    fn read_past(&self, stdin: &mut impl BufRead, mark: &str) -> String {
        loop {
            match self.read(stdin) {
                Some(line) if line.contains(mark) => return line,
                Some(_) => {}
                None => std::process::exit(0),
            }
        }
    }

    fn queue(&self, line: &str, stdin: &mut impl BufRead) {
        lifecycle(line, "started");
        self.tool_use("toolu-long", "Bash", r#"{"command":"sleep 600"}"#);
        let mut next = String::new();
        while let Some(read) = self.read(stdin) {
            if read.contains(r#""type":"user""#) {
                lifecycle(&read, "queued");
                next = read;
                break;
            }
        }
        if self.ctl("queue-crash") {
            echoed(&next);
            std::process::exit(1);
        }
        if self.ctl("queue-drop") {
            while self.ctl("keep-queued") {
                std::thread::sleep(SPIN);
            }
            lifecycle(&next, "cancelled");
            return self.result("success", false, 1, "");
        }
        drain(stdin);
        std::process::exit(0);
    }

    fn ask(&self, prompt: &str, stdin: &mut impl BufRead) {
        if let Some(spec) = prompt
            .split_once("E2E_ASK_BG_HELPER:")
            .map(|(_, rest)| rest.trim())
            .filter(|s| !s.is_empty())
            && let Some((helper, _)) = spec.split_once("||")
        {
            let helper = escape(helper.trim());
            let agent_id = format!("toolu-bg-agent-{}", self.turn);
            let task_id = format!("bg-task-{}", self.turn);
            self.tool_use(
                &agent_id,
                "Task",
                &format!(r#"{{"subagent_type":"{helper}","run_in_background":true}}"#),
            );
            emit(&format!(
                r#"{{"type":"system","subtype":"task_started","task_id":"{task_id}","tool_use_id":"{agent_id}","session_id":"{}"}}"#,
                self.sid
            ));
            emit(&format!(
                r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"{agent_id}","content":"Async agent launched. agentId: {task_id}"}}]}},"session_id":"{}"}}"#,
                self.sid
            ));
            return;
        }
        if let Some(cmd) = prompt
            .split_once("E2E_ASK_UNKNOWN_HELPER:")
            .map(|(_, rest)| rest.trim())
            .filter(|s| !s.is_empty())
        {
            let cmd = escape(cmd);
            let tool_id = format!("toolu-unk-{}", self.turn);
            let req_id = format!("perm-unk-{}", self.turn);
            let agent_id = format!("unknown-agent-{}", self.turn);
            emit(&format!(
                r#"{{"type":"control_request","request_id":"{req_id}","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"{cmd}"}},"tool_use_id":"{tool_id}","agent_id":"{agent_id}"}}}}"#
            ));
            loop {
                match self.read(stdin) {
                    Some(next) if next.contains("control_response") => break,
                    Some(_) => {}
                    None => std::process::exit(0),
                }
            }
            emit(&format!(
                r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"{tool_id}","content":"ok"}}]}},"session_id":"{}"}}"#,
                self.sid
            ));
            return;
        }
        if let Some(spec) = prompt
            .split_once("E2E_ASK_HELPER:")
            .map(|(_, rest)| rest.trim())
            .filter(|s| !s.is_empty())
            && let Some((helper, cmd)) = spec.split_once("||")
        {
            let helper = escape(helper.trim());
            let cmd = escape(cmd.trim());
            let agent_id = format!("toolu-agent-{}", self.turn);
            let child_id = format!("toolu-hcmd-{}", self.turn);
            let req_id = format!("perm-h-{}", self.turn);
            self.tool_use(
                &agent_id,
                "Agent",
                &format!(r#"{{"subagent_type":"{helper}"}}"#),
            );
            emit(&format!(
                r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"{child_id}","name":"Bash","input":{{"command":"{cmd}"}}}}]}},"parent_tool_use_id":"{agent_id}","session_id":"{}"}}"#,
                self.sid
            ));
            emit(&format!(
                r#"{{"type":"control_request","request_id":"{req_id}","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"{cmd}"}},"tool_use_id":"{child_id}"}}}}"#
            ));
            loop {
                match self.read(stdin) {
                    Some(next) if next.contains("control_response") => break,
                    Some(_) => {}
                    None => std::process::exit(0),
                }
            }
            emit(&format!(
                r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"{child_id}","content":"ok"}}]}},"parent_tool_use_id":"{agent_id}","session_id":"{}"}}"#,
                self.sid
            ));
            emit(&format!(
                r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"{agent_id}","content":"done"}}]}},"session_id":"{}"}}"#,
                self.sid
            ));
            return;
        }
        if let Some(spec) = prompt
            .split_once("E2E_ASK_PARALLEL:")
            .map(|(_, rest)| rest.trim())
            .filter(|s| !s.is_empty())
        {
            let cmds: Vec<&str> = spec
                .split("||")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            for (idx, cmd) in cmds.iter().enumerate() {
                let escaped = escape(cmd);
                let tool_id = format!("toolu-p-{}-{idx}", self.turn);
                let req_id = format!("perm-{}-{idx}", self.turn);
                self.tool_use(&tool_id, "Bash", &format!(r#"{{"command":"{escaped}"}}"#));
                emit(&format!(
                    r#"{{"type":"control_request","request_id":"{req_id}","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"{escaped}"}},"tool_use_id":"{tool_id}"}}}}"#
                ));
            }
            let mut answered = 0usize;
            while answered < cmds.len() {
                match self.read(stdin) {
                    Some(next) if next.contains("control_response") => answered += 1,
                    Some(_) => {}
                    None => std::process::exit(0),
                }
            }
            for idx in 0..cmds.len() {
                emit(&format!(
                    r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu-p-{}-{idx}","content":"ok"}}]}},"session_id":"{}"}}"#,
                    self.turn, self.sid
                ));
            }
            return;
        }
        if let Some((cmd, rule_reason)) = prompt
            .split_once("E2E_ASK_USER_RULE:")
            .map(|(_, rest)| (rest.trim(), true))
            .or_else(|| {
                prompt
                    .split_once("E2E_ASK_CMD:")
                    .map(|(_, rest)| (rest.trim(), false))
            })
            .filter(|(s, _)| !s.is_empty())
        {
            let escaped = escape(cmd);
            let tool_id = format!("toolu-cmd-{}", self.turn);
            let req_id = format!("perm-{}", self.turn);
            self.tool_use(&tool_id, "Bash", &format!(r#"{{"command":"{escaped}"}}"#));
            let reason = if rule_reason {
                r#","decision_reason_type":"rule""#
            } else {
                ""
            };
            emit(&format!(
                r#"{{"type":"control_request","request_id":"{req_id}","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"{escaped}"}},"tool_use_id":"{tool_id}"{reason}}}}}"#
            ));
            loop {
                match self.read(stdin) {
                    Some(next) if next.contains("control_response") => break,
                    Some(_) => {}
                    None => std::process::exit(0),
                }
            }
            emit(&format!(
                r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"{tool_id}","content":"ok"}}]}},"session_id":"{}"}}"#,
                self.sid
            ));
            return;
        }
        let tool = if self.ctl("ask") {
            self.tool_use("toolu-bash", "Bash", r#"{"command":"echo hi"}"#);
            emit(&format!(
                r#"{{"type":"control_request","request_id":"perm-{}","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"echo hi"}}}}}}"#,
                self.turn
            ));
            // A parallel call streams its next tool_use while the ask is still pending, and so does a subagent.
            self.tool_use("toolu-edit", "Edit", r#"{"file_path":"counter.txt"}"#);
            self.tool_use("toolu-task", "Task", r#"{"prompt":"look around"}"#);
            emit(&format!(
                r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"subagent looking"}}]}},"parent_tool_use_id":"toolu-task","session_id":"{}"}}"#,
                self.sid
            ));
            emit(&format!(
                r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu-sub","content":"ok"}}]}},"parent_tool_use_id":"toolu-task","session_id":"{}"}}"#,
                self.sid
            ));
            true
        } else if self.ctl("ask-question") {
            let custom = self.setting("questions");
            let questions = match custom.trim() {
                "" => {
                    r#"[{"question":"Ship it?","header":"Ship","multiSelect":false,"options":[{"label":"Yes","description":"ship now"},{"label":"No","description":"hold"}]}]"#
                }
                json => json,
            };
            emit(&format!(
                r#"{{"type":"control_request","request_id":"q-{}","request":{{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{{"questions":{questions}}}}}}}"#,
                self.turn
            ));
            false
        } else {
            return;
        };
        loop {
            match self.read(stdin) {
                Some(next) if next.contains("control_response") => break,
                Some(_) => {}
                None => std::process::exit(0),
            }
        }
        if tool {
            emit(&format!(
                r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu-bash","content":"hi"}}]}},"session_id":"{}"}}"#,
                self.sid
            ));
        }
    }

    fn ask_after_turn(&self, prompt: &str, stdin: &mut impl BufRead) {
        let Some(spec) = prompt
            .split_once("E2E_ASK_BG_HELPER:")
            .map(|(_, rest)| rest.trim())
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let Some((_, cmd)) = spec.split_once("||") else {
            return;
        };
        let cmd = escape(cmd.trim());
        let agent_id = format!("toolu-bg-agent-{}", self.turn);
        let task_id = format!("bg-task-{}", self.turn);
        let child_id = format!("toolu-bg-cmd-{}", self.turn);
        let req_id = format!("perm-bg-{}", self.turn);
        emit(&format!(
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"{child_id}","name":"Bash","input":{{"command":"{cmd}"}}}}]}},"parent_tool_use_id":"{agent_id}","session_id":"{}"}}"#,
            self.sid
        ));
        emit(&format!(
            r#"{{"type":"control_request","request_id":"{req_id}","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"{cmd}"}},"tool_use_id":"{child_id}","agent_id":"{task_id}"}}}}"#
        ));
        loop {
            match self.read(stdin) {
                Some(next) if next.contains("control_response") => break,
                Some(_) => {}
                None => std::process::exit(0),
            }
        }
        emit(&format!(
            r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"{child_id}","content":"ok"}}]}},"parent_tool_use_id":"{agent_id}","session_id":"{}"}}"#,
            self.sid
        ));
        emit(&format!(
            r#"{{"type":"system","subtype":"task_notification","task_id":"{task_id}","tool_use_id":"{agent_id}","status":"completed","session_id":"{}"}}"#,
            self.sid
        ));
    }

    fn answer(&self) {
        if self.validate {
            let report = read_trimmed(&self.base.join("validation-report"))
                .filter(|r| !r.is_empty())
                .unwrap_or_else(|| "The validation could not finish.".into());
            self.reply(&escape(&report).replace('\n', r"\n"));
        } else if self.ctl("needs-human") {
            self.reply("NEEDS-HUMAN: which database?");
        } else if self.ctl("idle-turn") {
            self.reply("nothing to do");
        } else if self.ctl("commit") {
            append(
                Path::new("notes.txt"),
                format!("turn {}\n", self.turn).as_bytes(),
            );
            let message = format!("turn {}", self.turn);
            let added = git(&["add", "notes.txt"]);
            if added {
                git(&["-c", "core.hooksPath=/dev/null", "commit", "-qm", &message]);
            }
            self.reply("committed");
        } else {
            let n = read_number(Path::new("counter.txt")) + 1;
            write_shared(Path::new("counter.txt"), format!("{n}\n").as_bytes());
            self.reply(&format!("counter is {n}"));
        }
    }

    /// An auto-compaction held open until `release`, as claude 2.1.337 streams one.
    fn compact(&self) {
        let sid = &self.sid;
        emit(&format!(
            r#"{{"type":"system","subtype":"status","status":"compacting","session_id":"{sid}"}}"#
        ));
        await_release(&self.base);
        emit(&format!(
            r#"{{"type":"system","subtype":"status","status":null,"compact_result":"success","session_id":"{sid}"}}"#
        ));
        emit(&format!(
            r#"{{"type":"system","subtype":"compact_boundary","compact_metadata":{{"trigger":"auto","pre_tokens":167000}},"session_id":"{sid}"}}"#
        ));
    }

    /// Emits each line of `script` as is, with `{sid}` as the session id and `{cwd}` as its dir.
    fn script(&self) {
        // WHY: `{cwd}` lands inside a JSON string, where a Windows dir's `\` must be escaped.
        let cwd = std::env::current_dir()
            .map(|d| escape(&d.display().to_string()))
            .unwrap_or_default();
        self.setting("script")
            .lines()
            .filter(|l| !l.trim().is_empty())
            .for_each(|l| match l.strip_prefix("@sleep ") {
                Some(ms) => {
                    std::thread::sleep(Duration::from_millis(ms.trim().parse().unwrap_or(0)))
                }
                None => emit(&l.replace("{sid}", &self.sid).replace("{cwd}", &cwd)),
            });
    }

    /// Ticks every unchecked box in the plan `tick-plan` names, on the turn its second line names.
    fn tick_plan(&self) {
        let setting = self.setting("tick-plan");
        let mut lines = setting.split('\n');
        let plan = lines.next().unwrap_or_default();
        let at = lines.next().unwrap_or_default();
        if plan.is_empty() || !(at.is_empty() || at == self.turn.to_string()) {
            return;
        }
        let Ok(content) = fs::read_to_string(plan) else {
            return;
        };
        let body = content.trim_suffix('\n');
        let ticked: String = if content.is_empty() {
            String::new()
        } else {
            body.split('\n')
                .map(|l| {
                    if unchecked(l) {
                        l.replacen("[ ]", "[x]", 1)
                    } else {
                        l.to_string()
                    }
                })
                .map(|l| l + "\n")
                .collect()
        };
        let tick = format!("{plan}.tick");
        fs::write(&tick, ticked).expect("write the ticked plan");
        fs::rename(&tick, plan).expect("replace the plan");
    }
}

/// `^[ \t]*[-*+][ \t]+\[ \]`
fn unchecked(line: &str) -> bool {
    let rest = line.trim_start_matches([' ', '\t']);
    let Some(rest) = rest.strip_prefix(['-', '*', '+']) else {
        return false;
    };
    let after = rest.trim_start_matches([' ', '\t']);
    after.len() < rest.len() && after.starts_with("[ ]")
}

fn echoed(line: &str) {
    if std::env::args().any(|arg| arg == "--replay-user-messages") {
        let line = line.trim_start().trim_start_matches('{');
        emit(&format!(
            r#"{{"isReplay":true,"origin":{{"kind":"human"}},{line}"#
        ));
    }
}

/// The last `"uuid":"…"` in `line`, as sed's greedy match finds it; empty when none.
fn lifecycle(line: &str, state: &str) {
    const KEY: &str = r#""uuid":""#;
    let uuid = line
        .rmatch_indices(KEY)
        .find_map(|(at, _)| {
            let value = &line[at + KEY.len()..];
            value.find('"').map(|end| &value[..end])
        })
        .unwrap_or_default();
    emit(&format!(
        r#"{{"type":"command_lifecycle","command_uuid":"{uuid}","state":"{state}"}}"#
    ));
}

/// The launch env's `HYPRLAYER_*` and `CLAUDE*` lines, in environ order, as `env | grep` prints them.
fn agent_env() -> String {
    let env: String = std::env::vars_os()
        .map(|(k, v)| format!("{}={}\n", k.to_string_lossy(), v.to_string_lossy()))
        .collect();
    env.lines()
        .filter(|l| l.starts_with("HYPRLAYER_") || l.starts_with("CLAUDE"))
        .map(|l| format!("{l}\n"))
        .collect()
}

#[cfg(unix)]
fn exit_slowly_on_term() {
    extern "C" fn on_term(_: libc::c_int) {
        unsafe {
            libc::sleep(2);
            libc::_exit(143);
        }
    }
    unsafe {
        libc::signal(libc::SIGTERM, on_term as *const () as libc::sighandler_t);
    }
}

/// Windows ends a process with no signal it could delay.
#[cfg(not(unix))]
fn exit_slowly_on_term() {}

fn git(args: &[&str]) -> bool {
    Command::new("git")
        .args(args)
        .stdin(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn await_release(base: &Path) {
    let release = base.join("release");
    while !release.exists() {
        std::thread::sleep(SPIN);
    }
    let _ = fs::remove_file(release);
}

/// sed's `s/\\/\\\\/g; s/"/\\"/g`.
fn escape(text: &str) -> String {
    text.replace('\\', r"\\").replace('"', r#"\""#)
}

/// A file as `$(cat …)` reads it: trailing newlines dropped.
fn read_trimmed(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    Some(text.trim_end_matches('\n').to_string())
}

fn read_number(path: &Path) -> i64 {
    read_trimmed(path).map_or(0, |n| n.trim().parse().unwrap_or(0))
}

/// Remote Control's reply between turns: `REMOTE_URL` while it is on.
fn remote_control(line: &str) {
    let id = request_id(line);
    let response = if line.contains(r#""enabled":true"#) {
        format!(r#"{{"session_url":"{REMOTE_URL}"}}"#)
    } else {
        "{}".to_string()
    };
    emit(&format!(
        r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{response}}}}}"#
    ));
}

fn prompt_of(line: &str) -> String {
    let sent: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
    let content = &sent["message"]["content"];
    content.as_str().map(str::to_string).unwrap_or_else(|| {
        content
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    })
}

fn request_id(line: &str) -> &str {
    line.split(r#""request_id":""#)
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_default()
}

fn emit(line: &str) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
        std::process::exit(1);
    }
}

fn leave(lingers: u64) -> ! {
    close_stdout();
    std::thread::sleep(Duration::from_millis(lingers));
    std::process::exit(0);
}

fn close_stdout() {
    #[cfg(unix)]
    unsafe {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        drop(OwnedFd::from_raw_fd(std::io::stdout().as_raw_fd()));
    }
    #[cfg(windows)]
    unsafe {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        drop(OwnedHandle::from_raw_handle(
            std::io::stdout().as_raw_handle(),
        ));
    }
}

// WHY: on Windows two stand-in processes in the same sandbox can briefly collide with ERROR_SHARING_VIOLATION.
fn retry_io<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut tries = 0;
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(_) if tries < 20 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    }
}

fn write_shared(path: &Path, bytes: &[u8]) {
    retry_io(|| fs::write(path, bytes)).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

fn append(path: &Path, bytes: &[u8]) {
    retry_io(|| {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut f| f.write_all(bytes))
    })
    .unwrap_or_else(|e| panic!("append to {}: {e}", path.display()));
}

fn touch(path: &Path) {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("touch a control");
}

fn drain(stdin: &mut impl BufRead) {
    let _ = std::io::copy(stdin, &mut std::io::sink());
}
