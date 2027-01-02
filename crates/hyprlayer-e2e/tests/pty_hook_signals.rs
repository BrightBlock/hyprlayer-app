//! PTY claude and codex launched by the server: the hooks, MCP and plugin each launch injects,
//! the state their hook signals fold into, the post-deny settle, token revocation, the codex
//! version gate and its server-side mint, `off`, a user's own `--settings`, and the `hook`
//! face's never-block contract.
//!
//! The harnesses are `agent_stub`'s PTY claude and codex, which run exactly the hook commands
//! their argv and settings name; nothing here covers the real binaries.

use std::path::Path;
use std::time::{Duration, Instant};

use hyprlayer_core::claude::terminal::CLAUDE_HOOK_EVENTS;
use hyprlayer_core::codex::terminal::CODEX_HOOK_EVENTS;
use hyprlayer_core::models::{
    AgentControlLevel, PermissionMode, PtyAgentState, PtyLaunchSession, UiRequest, WorktreeMode,
};
use hyprlayer_core::runtime::agent_control::AGENT_ENV;
use hyprlayer_core::runtime::agent_control::inject::all_mcp_tools;
use hyprlayer_core::{Harness, Stage};
use hyprlayer_e2e::agent_stub::{
    McpDriver, PTY_CLAUDE, PTY_CODEX, agent_env, appears, env_var, install, launch_log, launch_pty,
    lines, run_face, set_engine, set_level, stub_dir, tool_failed, tool_text, type_line,
};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{
    Journey, Request, RuntimeEvent, Sandbox, Server, Value, events_until, eventually, json,
    keystrokes, read_until, text, wait_for_exit,
};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::events::TARGETED_EVENTS;
use hyprlayer_server::streams::StreamStartOpts;
use tokio::sync::mpsc::Receiver;

const IO: Duration = Duration::from_secs(30);
/// The settle needs 2 s of quiet; the plan allows it 4.
const SETTLE_BOUND: Duration = Duration::from_secs(4);

#[derive(Debug, Clone)]
struct Change {
    state: PtyAgentState,
    provider: Option<String>,
    activity: Option<String>,
    last_reply: Option<String>,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pty_hook_signals() {
    let sandbox = Sandbox::new();
    let codex = sandbox.stage_tool("codex", PTY_CODEX);
    let pty_claude = install(&sandbox, "pty-claude", PTY_CLAUDE);
    let codex_old = install(
        &sandbox,
        "codex-old",
        &format!(
            "#!/bin/sh\nPTY_CODEX_VERSION=0.163.0 exec '{}' \"$@\"\n",
            codex.display()
        ),
    );
    let user_settings = sandbox.root.join("user-settings.json");
    std::fs::write(&user_settings, "{}\n").expect("write the user's settings");
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("pty_hook_signals", &sandbox);
    let staged = stage_server_in(&sandbox, "App Support (dev)");
    let ctl = dunce::canonicalize(&staged).expect("the staged server binary");
    j.alias(ctl.display().to_string(), "$CTL");
    j.alias(staged.display().to_string(), "$CTL");
    j.alias(ctl.display().to_string().replace('\\', "/"), "$CTL");
    let launch_root = sandbox.app_data.join("agent-control").join("launch");

    let server = Server::start_from(&staged, &sandbox).await;
    let c = server.client();
    let mut rx = c.take_events().expect("the desktop's runtime events");
    let quiet = server.connect().await;
    let mut quiet_rx = quiet
        .take_events()
        .expect("the unannounced client's events");
    j.call(
        &c,
        Request::AnnounceClient {
            client_id: "desktop-a".into(),
            device: "device-a".into(),
            capabilities: TARGETED_EVENTS.iter().map(|k| k.to_string()).collect(),
        },
    )
    .await
    .expect("announce_client");
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "Hooks").await;
    let ws = text(&view, "/item/id");
    let worktree = text(&view, "/item/worktreePath");
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;
    set_engine(&mut j, &c, "codex", &codex, &[]).await;

    j.step("the launch injects hooks, MCP and the plugin");
    let (launched, mut claude_events) = launch_pty(&c, &ws, "claude-code").await;
    let term = launched.terminal_id.clone();
    let sid = launched.provider_session_id.clone().unwrap_or_default();
    j.alias(&term, "$CLAUDE_TERMINAL");
    j.alias(&sid, "$CLAUDE_SESSION");
    let log = launch_log(&sandbox, &term);
    appears(&log.join("hooks.log")).await;
    let argv = lines(&log.join("argv"));
    let env = agent_env(&sandbox, &term);
    let token = env_var(&env, "HYPRLAYER_AGENT_TOKEN").to_string();
    j.alias(&token, "$CLAUDE_TOKEN");
    let dir = launch_root.join(&term);
    let launch_dir_live = dir.is_dir();
    let plugin_dir = argv.get(5).map(|p| Path::new(p).is_dir()).unwrap_or(false);
    // Versioned, so it would pin the golden to one server release.
    if let Some(plugin) = argv.get(5) {
        j.alias(plugin, "$PLUGIN");
    }
    let shape = argv.len() == 8
        && argv[0] == "--mcp-config"
        && argv[1] == dir.join("mcp.json").display().to_string()
        && argv[2] == "--settings"
        && argv[3] == dir.join("settings.json").display().to_string()
        && argv[4] == "--plugin-dir"
        && plugin_dir
        && argv[6] == "--session-id"
        && argv[7] == sid;
    j.guard(
        "argv is --mcp-config, --settings, --plugin-dir from the launch dir, then the session id the launch returned",
        launched.hooked && shape && launch_dir_live && !sid.is_empty(),
        json!({ "hooked": launched.hooked, "argv": argv, "launchDirLive": launch_dir_live }),
    );
    let settings = sandbox.read_json(&log.join("settings.json"));
    let quoted = format!("'{}'", ctl.display().to_string().replace('\\', "/"));
    let hooks: Vec<(String, bool)> = settings["hooks"]
        .as_object()
        .map(|hooks| {
            hooks
                .iter()
                .map(|(event, hook)| {
                    let command = text(hook, "/0/hooks/0/command");
                    (
                        event.clone(),
                        command == format!("{quoted} hook claude {event}"),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let mut events: Vec<&str> = hooks.iter().map(|(e, _)| e.as_str()).collect();
    events.sort();
    let mut expected = CLAUDE_HOOK_EVENTS.to_vec();
    expected.sort();
    let status_line = text(&settings, "/statusLine/command");
    j.guard(
        "the settings file runs `<ctl> hook claude <Event>` for all 14 events, and `<ctl> statusline claude`",
        events == expected
            && hooks.iter().all(|(_, ok)| *ok)
            && status_line == format!("{quoted} statusline claude"),
        json!({
            "events": events,
            "commandsRunCtl": hooks.iter().all(|(_, ok)| *ok),
            "statusLine": status_line,
        }),
    );
    let allow: Vec<String> = settings["permissions"]["allow"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let expected_allow: Vec<String> = all_mcp_tools()
        .map(|tool| format!("mcp__hyprlayer__{tool}"))
        .collect();
    j.guard(
        "the same file allows every hyprlayer MCP tool, read_terminal and read_prompt included",
        allow == expected_allow
            && allow.iter().any(|r| r == "mcp__hyprlayer__read_terminal")
            && allow.iter().any(|r| r == "mcp__hyprlayer__read_prompt"),
        json!({ "allow": allow }),
    );
    let mcp = sandbox.read_json(&log.join("mcp.json"));
    let server_entry = &mcp["mcpServers"]["hyprlayer"];
    let mut mcp_env: Vec<String> = server_entry["env"]
        .as_object()
        .map(|e| e.keys().cloned().collect())
        .unwrap_or_default();
    mcp_env.sort();
    let mcp_ok = server_entry["command"] == json!(ctl.display().to_string())
        && server_entry["args"] == json!(["mcp"])
        && server_entry["env"]["HYPRLAYER_AGENT_TOKEN"] == json!(token)
        && server_entry["env"]["HYPRLAYER_TERMINAL_ID"] == json!(term);
    j.guard(
        "the MCP config runs `<ctl> mcp` with this terminal's identity",
        mcp_ok,
        json!({ "command": server_entry["command"], "args": server_entry["args"], "env": mcp_env }),
    );
    let ctl_env = dunce::canonicalize(env_var(&env, "HYPRLAYER_CTL")).ok();
    let env_ok = env_var(&env, "HYPRLAYER_TERMINAL_ID") == term
        && env_var(&env, "HYPRLAYER_WORKSTREAM_ID") == ws
        && env_var(&env, "HYPRLAYER_SOCKET") == sandbox.socket().display().to_string()
        && ctl_env.as_deref() == Some(ctl.as_path())
        && !token.is_empty();
    j.guard(
        "env names this terminal, its workstream, the socket and the server binary",
        env_ok,
        json!({ "identityKeys": sorted(
            &env.iter()
                .map(|(k, _)| k.as_str())
                .filter(|k| AGENT_ENV.contains(k))
                .collect::<Vec<_>>(),
        ) }),
    );

    j.step("SessionStart records the provider session");
    let seen = changes_until(&mut rx, &term, |c| c.state == PtyAgentState::Idle).await;
    let last = seen.last().cloned();
    j.guard(
        "the launch reads starting, then SessionStart idles it with the provider session",
        states(&seen) == ["starting", "idle"]
            && last.as_ref().and_then(|c| c.provider.clone()) == Some(sid.clone()),
        json!({ "states": states(&seen), "provider": last.and_then(|c| c.provider) }),
    );
    let listed = pty_agent(&mut j, &c, &ws, &term).await;
    j.guard(
        "list_pty_agents shows it hooked and idle on that session",
        listed["hooked"] == json!(true)
            && listed["state"] == json!("idle")
            && listed["providerSessionId"] == json!(sid),
        json!({ "listed": listed }),
    );

    j.step("a prompt works, then Stop settles with the reply");
    type_line(&c, &term, "work").await;
    let seen = changes_until(&mut rx, &term, |c| c.state == PtyAgentState::Idle).await;
    let last = seen.last().cloned();
    j.guard(
        "working, then idle with Stop's reply and the last tool as activity",
        states(&seen) == ["working", "idle"]
            && last.as_ref().and_then(|c| c.last_reply.clone()).as_deref() == Some("done: work")
            && last.as_ref().and_then(|c| c.activity.clone()).as_deref() == Some("Bash ls -la"),
        json!({
            "states": states(&seen),
            "lastReply": last.as_ref().and_then(|c| c.last_reply.clone()),
            "activity": last.and_then(|c| c.activity),
        }),
    );

    j.step("a permission ask blocks");
    type_line(&c, &term, "ask").await;
    let seen = changes_until(&mut rx, &term, |c| {
        c.state == PtyAgentState::AwaitingPermission
    })
    .await;
    j.guard(
        "PermissionRequest reads awaiting_permission",
        states(&seen) == ["awaiting_permission"],
        json!({ "states": states(&seen) }),
    );

    j.step("another tool's hooks leave the ask open");
    // A line typed before the prompt is drawn lands under the input box, which reads as the ask
    // answered (no hook reports one), so each line typed at a prompt waits for it.
    read_until(&mut claude_events, "Tab to amend", IO).await;
    // A parallel or subagent tool: its PreToolUse and PostToolUse don't answer the prompt on screen.
    type_line(&c, &term, "tools").await;
    let parallel = changes_within(&mut rx, &term, SETTLE_BOUND).await;
    let listed = pty_agent(&mut j, &c, &ws, &term).await;
    j.guard(
        "a Read's PreToolUse and PostToolUse during the Bash ask change nothing, and no settle idles it",
        parallel.is_empty() && listed["state"] == json!("awaiting_permission"),
        json!({ "states": states(&parallel), "listed": listed["state"] }),
    );

    j.step("a deny settles after quiet output");
    let stops_before = count(&log.join("hooks.log"), "Stop ");
    // xterm's own focus report: not a person at the keyboard, so it must not arm the settle.
    c.terminal_write(term.clone(), keystrokes("\x1b[I"))
        .await
        .expect("terminal_write");
    let unarmed = changes_within(&mut rx, &term, Duration::from_secs(3)).await;
    j.guard(
        "a terminal reply alone leaves it asking",
        unarmed.is_empty(),
        json!({ "states": states(&unarmed) }),
    );
    // A person moving the prompt's highlight: the quiet after it must not read as a deny.
    c.terminal_write(term.clone(), keystrokes("\x1b[B"))
        .await
        .expect("terminal_write");
    let moved = changes_within(&mut rx, &term, SETTLE_BOUND).await;
    j.guard(
        "an arrow key with the prompt still on screen leaves it asking past the quiet window",
        moved.is_empty(),
        json!({ "states": states(&moved) }),
    );
    let denied_at = Instant::now();
    type_line(&c, &term, "n").await;
    let seen = changes_until(&mut rx, &term, |c| c.state == PtyAgentState::Idle).await;
    let elapsed = denied_at.elapsed();
    let stops_after = count(&log.join("hooks.log"), "Stop ");
    // No hook tells a deny from an allow: output under the box that comes back reads as the
    // allowed call running, until the quiet.
    j.guard(
        "the typed deny closes the prompt, reads working while the box redraws, and settles to idle after the quiet window, within 4 s, with no Stop",
        states(&seen) == ["working", "idle"]
            && elapsed >= Duration::from_millis(1900)
            && elapsed < SETTLE_BOUND
            && stops_after == stops_before,
        json!({
            "states": states(&seen),
            "afterQuiet": elapsed >= Duration::from_millis(1900),
            "within4s": elapsed < SETTLE_BOUND,
            "newStops": stops_after - stops_before,
        }),
    );

    j.step("a question blocks");
    type_line(&c, &term, "question").await;
    let seen = changes_until(&mut rx, &term, |c| {
        c.state == PtyAgentState::AwaitingQuestion
    })
    .await;
    j.guard(
        "AskUserQuestion reads awaiting_question",
        states(&seen) == ["awaiting_question"],
        json!({ "states": states(&seen) }),
    );

    j.step("/clear tracks the new session id");
    read_until(&mut claude_events, "Enter to select", IO).await;
    let cleared = format!("{sid}-cleared");
    type_line(&c, &term, "clear").await;
    let seen = changes_until(&mut rx, &term, |c| {
        c.state == PtyAgentState::Idle && c.provider.as_deref() == Some(cleared.as_str())
    })
    .await;
    let listed = pty_agent(&mut j, &c, &ws, &term).await;
    j.guard(
        "SessionEnd exits it, and SessionStart on the same token revives it on the new session",
        states(&seen) == ["exited", "idle"]
            && listed["providerSessionId"] == json!(cleared)
            && listed["state"] == json!("idle"),
        json!({ "states": states(&seen), "listed": listed }),
    );

    j.step("malformed payloads are ignored");
    type_line(&c, &term, "bad").await;
    type_line(&c, &term, "ask").await;
    let seen = changes_until(&mut rx, &term, |c| {
        c.state == PtyAgentState::AwaitingPermission
    })
    .await;
    // The stub logs a hook after it exits, which can trail the event it caused.
    eventually(IO, || {
        lines(&log.join("hooks.log"))
            .last()
            .is_some_and(|l| l.starts_with("PermissionRequest"))
    })
    .await;
    let hook_lines = lines(&log.join("hooks.log"));
    let bad: Vec<&String> = hook_lines.iter().rev().skip(1).take(3).collect();
    j.guard(
        "three bad Stop payloads exit 0 and change nothing before the next ask",
        states(&seen) == ["awaiting_permission"]
            && bad.len() == 3
            && bad.iter().all(|l| *l == "Stop exit=0"),
        json!({ "states": states(&seen), "badHooks": bad }),
    );

    j.step("the asked tool's own result ends the ask");
    read_until(&mut claude_events, "Tab to amend", IO).await;
    type_line(&c, &term, "approve").await;
    let seen = changes_until(&mut rx, &term, |c| c.state == PtyAgentState::Idle).await;
    j.guard(
        "PostToolUse for the asked Bash call reads working, then Stop idles it",
        states(&seen) == ["working", "idle"],
        json!({ "states": states(&seen) }),
    );

    j.step("exit revokes the token");
    type_line(&c, &term, "exit").await;
    let seen = changes_until(&mut rx, &term, |c| c.state == PtyAgentState::Exited).await;
    let exited = wait_for_exit(&mut claude_events, IO).await.is_some();
    let gone = gone_from_list(&c, &ws, &term).await;
    let dir_gone = eventually(IO, || !dir.exists()).await;
    j.guard(
        "SessionEnd reads exited, the PTY exits, and the server forgets it and its launch dir",
        states(&seen) == ["exited"] && exited && gone && dir_gone,
        json!({ "states": states(&seen), "ptyExited": exited, "unlisted": gone, "launchDirGone": dir_gone }),
    );
    let late = run_face(
        &["hook", "claude", "Stop"],
        &env,
        br#"{"session_id":"late","last_assistant_message":"after exit"}"#,
    )
    .await;
    let after = changes_within(&mut rx, &term, Duration::from_secs(1)).await;
    j.guard(
        "the old token's hook exits 0 and changes nothing",
        late.code == Some(0) && late.stdout.is_empty() && after.is_empty(),
        json!({ "exit": late.code, "stdout": late.stdout, "changes": after.len() }),
    );
    let refused = announce_refused(&server, &token).await;
    j.guard(
        "announce_agent with the old token is agent_control_denied",
        refused.0 == "agent_control_denied" && refused.1.contains("exited"),
        json!({ "code": refused.0, "message": refused.1 }),
    );

    j.step("codex launches hooked without a mint");
    let (launched, mut codex_events) = launch_pty(&c, &ws, "codex").await;
    let cterm = launched.terminal_id.clone();
    j.alias(&cterm, "$CODEX_TERMINAL");
    let clog = launch_log(&sandbox, &cterm);
    appears(&clog.join("hooks.log")).await;
    let cenv = agent_env(&sandbox, &cterm);
    j.alias(env_var(&cenv, "HYPRLAYER_AGENT_TOKEN"), "$CODEX_TOKEN");
    let cargv = lines(&clog.join("argv"));
    let shape = codex_argv(&cargv, &ctl);
    j.guard(
        "argv is the MCP pairs, a -c hook per event running `<ctl> hook codex <Event>`, the plan tool, then the trust bypass, and nothing else",
        launched.hooked
            && launched.provider_session_id.is_none()
            && shape["mcp"] == json!(true)
            && shape["events"] == json!(sorted(&CODEX_HOOK_EVENTS))
            && shape["commandsRunCtl"] == json!(true)
            && shape["endsWithTrustBypass"] == json!(true)
            && shape["planTool"] == json!(true)
            && cargv.len() == 29
            && env_var(&cenv, "HYPRLAYER_TERMINAL_ID") == cterm,
        json!({
            "hooked": launched.hooked,
            "launchSessionId": launched.provider_session_id,
            "argc": cargv.len(),
            "shape": shape,
        }),
    );
    let seen = changes_until(&mut rx, &cterm, |c| c.state == PtyAgentState::Idle).await;
    let minted = stub_dir(&sandbox).join("exec.log").exists();
    j.guard(
        "no exec mint runs; the session id arrives with SessionStart",
        !minted
            && seen.last().and_then(|c| c.provider.clone()).as_deref()
                == Some("codex-hooked-thread"),
        json!({ "minted": minted, "states": states(&seen), "provider": seen.last().and_then(|c| c.provider.clone()) }),
    );
    type_line(&c, &cterm, "work").await;
    let work = changes_until(&mut rx, &cterm, |c| c.state == PtyAgentState::Idle).await;
    type_line(&c, &cterm, "ask").await;
    let ask = changes_until(&mut rx, &cterm, |c| {
        c.state == PtyAgentState::AwaitingPermission
    })
    .await;
    type_line(&c, &cterm, "esc").await;
    let esc = changes_until(&mut rx, &cterm, |c| c.state == PtyAgentState::Idle).await;
    type_line(&c, &cterm, "exit").await;
    let exit = changes_until(&mut rx, &cterm, |c| c.state == PtyAgentState::Exited).await;
    wait_for_exit(&mut codex_events, IO).await;
    j.guard(
        "codex's turn, ask, Interrupt and SessionEnd fold like claude's",
        states(&work) == ["working", "idle"]
            && work.last().and_then(|c| c.last_reply.clone()).as_deref() == Some("done: work")
            && states(&ask) == ["awaiting_permission"]
            && states(&esc) == ["idle"]
            && states(&exit) == ["exited"],
        json!({
            "work": states(&work),
            "lastReply": work.last().and_then(|c| c.last_reply.clone()),
            "ask": states(&ask),
            "esc": states(&esc),
            "exit": states(&exit),
        }),
    );
    let acks = lines(&clog.join("acks.log"));
    let hook_calls = lines(&clog.join("hooks.log"));
    j.guard(
        "every hook call printed {} and exited 0",
        acks.len() == 8
            && acks.iter().all(|a| a == "ok")
            && hook_calls.len() == 8
            && hook_calls.iter().all(|l| l.ends_with(" exit=0")),
        json!({ "calls": hook_calls.len(), "acks": acks }),
    );

    j.step("old codex launches unhooked and minted");
    set_engine(&mut j, &c, "codex", &codex_old, &[]).await;
    let (launched, mut old_events) = launch_pty(&c, &ws, "codex").await;
    let oterm = launched.terminal_id.clone();
    j.alias(&oterm, "$OLD_CODEX_TERMINAL");
    let olog = launch_log(&sandbox, &oterm);
    appears(&olog.join("env")).await;
    let oargv = lines(&olog.join("argv"));
    let oenv = agent_env(&sandbox, &oterm);
    j.alias(env_var(&oenv, "HYPRLAYER_AGENT_TOKEN"), "$OLD_CODEX_TOKEN");
    let exec_log = lines(&stub_dir(&sandbox).join("exec.log"));
    let unlisted = !listed_ids(&c, &ws).await.contains(&oterm);
    j.guard(
        "below 0.164 nothing is injected, one exec mint names the session, and it isn't listed",
        !launched.hooked
            && launched.provider_session_id.as_deref() == Some("minted-thread-e2e")
            && oargv == ["resume", "minted-thread-e2e"]
            && exec_log.len() == 1
            && exec_log[0].starts_with("exec --json")
            && unlisted,
        json!({
            "hooked": launched.hooked,
            "provider": launched.provider_session_id,
            "argv": oargv,
            "mints": exec_log.len(),
            "unlisted": unlisted,
        }),
    );
    type_line(&c, &oterm, "exit").await;
    wait_for_exit(&mut old_events, IO).await;
    j.guard(
        "it fires no hooks",
        !olog.join("hooks.log").exists(),
        json!({ "hooks": lines(&olog.join("hooks.log")).len() }),
    );
    set_engine(&mut j, &c, "codex", &codex, &[]).await;

    j.step("a codex session out of bypass has no mutating access");
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    let (session_id, _stream) =
        start_codex(&mut j, &c, &ws, PermissionMode::BypassPermissions).await;
    let slog = launch_log(&sandbox, &session_id);
    appears(&slog.join("env")).await;
    let benv = agent_env(&sandbox, &session_id);
    let bypass_token = env_var(&benv, "HYPRLAYER_AGENT_TOKEN").to_string();
    j.alias(&bypass_token, "$BYPASS_CODEX_TOKEN");
    let bargs = mcp_args(&lines(&slog.join("argv")));
    let mut mcp = McpDriver::start(&benv, false);
    mcp.initialize("2025-06-18").await;
    let who = whoami(&mut mcp).await;
    let reveal = mcp
        .call(
            "reveal",
            json!({ "kind": "file", "path": format!("{worktree}/README.md") }),
        )
        .await;
    let revealed = events_until(&mut rx, IO, |e| {
        matches!(
            e,
            RuntimeEvent::UiRequested {
                request: UiRequest::Reveal { .. }
            }
        )
    })
    .await
    .iter()
    .any(|e| {
        matches!(
            e,
            RuntimeEvent::UiRequested {
                request: UiRequest::Reveal { .. }
            }
        )
    });
    j.guard(
        "launched in bypass: a writable MCP face, whoami full, and a mutating reveal reaches the desktop",
        bargs == "['mcp']"
            && who["level"] == json!("full")
            && who["permissionMode"] == json!(PermissionMode::BypassPermissions)
            && !tool_failed(&reveal)
            && revealed,
        json!({
            "mcpArgs": bargs,
            "level": who["level"],
            "mode": who["permissionMode"],
            "revealOk": !tool_failed(&reveal),
            "revealed": revealed,
        }),
    );
    drop(mcp);
    let in_place = j
        .call(
            &c,
            Request::SetSessionPermissionMode {
                session_id: session_id.clone(),
                mode: Some(PermissionMode::Default),
            },
        )
        .await
        .err();
    j.guard(
        "codex can't switch in place, so a mode change is a restart",
        in_place.is_some(),
        json!({ "refused": in_place.is_some() }),
    );
    let (_session, _mode, _sid, _restarted) = c
        .restart_session_stream(
            session_id.clone(),
            None,
            None,
            Some(PermissionMode::Default),
        )
        .await
        .expect("restart_session");
    let relaunched = eventually(IO, || {
        let token = env_var(&agent_env(&sandbox, &session_id), "HYPRLAYER_AGENT_TOKEN").to_string();
        !token.is_empty() && token != bypass_token
    })
    .await;
    let denv = agent_env(&sandbox, &session_id);
    j.alias(
        env_var(&denv, "HYPRLAYER_AGENT_TOKEN"),
        "$DEFAULT_CODEX_TOKEN",
    );
    let dargs = mcp_args(&lines(&slog.join("argv")));
    let old = announce_refused(&server, &bypass_token).await;
    // A client that ignores `--read-only` gets the plain face, so the refusal below is the server's.
    let mut mcp = McpDriver::start(&denv, false);
    mcp.initialize("2025-06-18").await;
    let who = whoami(&mut mcp).await;
    let reveal = mcp
        .call(
            "reveal",
            json!({ "kind": "file", "path": format!("{worktree}/README.md") }),
        )
        .await;
    let spawn = mcp
        .call(
            "spawn_agent",
            json!({ "prompt": "review this", "harness": "codex" }),
        )
        .await;
    let refused = |r: &Value| {
        tool_failed(r)
            && tool_text(r).starts_with("agent_control_denied")
            && tool_text(r).contains("only in bypass mode")
    };
    j.guard(
        "restarted in Default: a read-only MCP face and the bypass token revoked",
        relaunched && dargs == "['mcp','--read-only']" && old.0 == "agent_control_denied",
        json!({ "relaunched": relaunched, "mcpArgs": dargs, "oldToken": old.0 }),
    );
    j.guard(
        "whoami still says full, yet reveal and spawn_agent are refused for codex outside bypass",
        who["level"] == json!("full")
            && who["permissionMode"] == json!(PermissionMode::Default)
            && refused(&reveal)
            && refused(&spawn),
        json!({
            "level": who["level"],
            "mode": who["permissionMode"],
            "reveal": tool_text(&reveal),
            "spawnAgent": tool_text(&spawn),
        }),
    );
    drop(mcp);
    set_level(&mut j, &c, AgentControlLevel::Read).await;

    j.step("an unannounced client hears nothing");
    let heard: Vec<RuntimeEvent> = std::iter::from_fn(|| quiet_rx.try_recv().ok()).collect();
    let targeted = heard
        .iter()
        .filter(|e| {
            matches!(
                e,
                RuntimeEvent::PtyAgentChanged { .. } | RuntimeEvent::UiRequested { .. }
            )
        })
        .count();
    j.guard(
        "no PtyAgentChanged or UiRequested, though it heard broadcasts",
        targeted == 0 && !heard.is_empty(),
        json!({ "targeted": targeted, "heardBroadcasts": !heard.is_empty() }),
    );

    j.step("engine args and bypass follow the injected flags");
    set_engine(&mut j, &c, "claude-code", &pty_claude, &["--verbose"]).await;
    let (launched, _stream_id, mut bypass_events) = c
        .pty_launch_stream(
            ws.clone(),
            "claude-code".into(),
            PtyLaunchSession {
                session_id: None,
                resume: false,
                bypass: true,
                model: None,
                permission_mode: None,
                effort: None,
                first_prompt: None,
                stage: None,
            },
            80,
            24,
        )
        .await
        .expect("pty_launch");
    let bterm = launched.terminal_id.clone();
    let bsid = launched.provider_session_id.clone().unwrap_or_default();
    j.alias(&bterm, "$BYPASS_TERMINAL");
    j.alias(&bsid, "$BYPASS_SESSION");
    let blog = launch_log(&sandbox, &bterm);
    appears(&blog.join("hooks.log")).await;
    j.alias(
        env_var(&agent_env(&sandbox, &bterm), "HYPRLAYER_AGENT_TOKEN"),
        "$BYPASS_TOKEN",
    );
    let bargv = lines(&blog.join("argv"));
    let flags: Vec<&str> = bargv
        .iter()
        .map(String::as_str)
        .filter(|a| a.starts_with("--"))
        .collect();
    j.guard(
        "injected flags, then the engine's args, the session id and the bypass flag",
        launched.hooked
            && flags
                == [
                    "--mcp-config",
                    "--settings",
                    "--plugin-dir",
                    "--verbose",
                    "--session-id",
                    "--dangerously-skip-permissions",
                ]
            && bargv.get(8) == Some(&bsid),
        json!({ "hooked": launched.hooked, "flags": flags, "sessionIdAfterFlag": bargv.get(8) == Some(&bsid) }),
    );
    let bypass_env = agent_env(&sandbox, &bterm);
    c.report_agent_signal(
        env_var(&bypass_env, "HYPRLAYER_AGENT_TOKEN").to_string(),
        hyprlayer_core::models::AgentSignal {
            event: "UserPromptSubmit".into(),
            permission_mode: Some("default".into()),
            ..Default::default()
        },
    )
    .await
    .expect("report_agent_signal");
    let mut bypass_mcp = McpDriver::start(&bypass_env, false);
    bypass_mcp.initialize("2025-06-18").await;
    let lowered = whoami(&mut bypass_mcp).await;
    drop(bypass_mcp);
    j.guard(
        "a bypass PTY agent that reports default mode loses bypass's control level",
        lowered["permissionMode"] == "default" && lowered["level"] == "read",
        json!({ "permissionMode": lowered["permissionMode"], "level": lowered["level"] }),
    );
    type_line(&c, &bterm, "exit").await;
    wait_for_exit(&mut bypass_events, IO).await;
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;

    j.step("off disables injection");
    set_level(&mut j, &c, AgentControlLevel::Off).await;
    let (launched, mut off_events) = launch_pty(&c, &ws, "claude-code").await;
    let off_sid = launched.provider_session_id.clone().unwrap_or_default();
    j.alias(&launched.terminal_id, "$OFF_TERMINAL");
    j.alias(&off_sid, "$OFF_SESSION");
    let off_log = launch_log(&sandbox, &format!("session-{off_sid}"));
    appears(&off_log.join("env")).await;
    let off_argv = lines(&off_log.join("argv"));
    let off_env: Vec<String> = agent_env(&sandbox, &format!("session-{off_sid}"))
        .into_iter()
        .map(|(k, _)| k)
        .filter(|k| AGENT_ENV.contains(&k.as_str()))
        .collect();
    let off_unlisted = !listed_ids(&c, &ws).await.contains(&launched.terminal_id);
    j.guard(
        "only the session id; no agent identity env, not hooked, not listed",
        !launched.hooked
            && off_argv == ["--session-id", off_sid.as_str()]
            && off_env.is_empty()
            && off_unlisted,
        json!({ "hooked": launched.hooked, "argv": off_argv, "identityEnv": off_env, "unlisted": off_unlisted }),
    );
    type_line(&c, &launched.terminal_id, "exit").await;
    wait_for_exit(&mut off_events, IO).await;
    set_level(&mut j, &c, AgentControlLevel::Read).await;

    j.step("a user --settings disables hooks");
    let user = user_settings.display().to_string();
    set_engine(
        &mut j,
        &c,
        "claude-code",
        &pty_claude,
        &["--settings", &user],
    )
    .await;
    let (launched, mut user_events) = launch_pty(&c, &ws, "claude-code").await;
    let uterm = launched.terminal_id.clone();
    let usid = launched.provider_session_id.clone().unwrap_or_default();
    j.alias(&uterm, "$USER_SETTINGS_TERMINAL");
    j.alias(&usid, "$USER_SETTINGS_SESSION");
    let ulog = launch_log(&sandbox, &uterm);
    appears(&ulog.join("env")).await;
    let uargv = lines(&ulog.join("argv"));
    let uenv = agent_env(&sandbox, &uterm);
    j.alias(
        env_var(&uenv, "HYPRLAYER_AGENT_TOKEN"),
        "$USER_SETTINGS_TOKEN",
    );
    let unlisted = !listed_ids(&c, &ws).await.contains(&uterm);
    j.guard(
        "hooks, MCP and the plugin are all skipped; the user's settings pass through; identity env stays",
        !launched.hooked
            && uargv == ["--settings", user.as_str(), "--session-id", usid.as_str()]
            && env_var(&uenv, "HYPRLAYER_TERMINAL_ID") == uterm
            && unlisted,
        json!({ "hooked": launched.hooked, "argv": uargv, "identityEnv": env_var(&uenv, "HYPRLAYER_TERMINAL_ID") == uterm, "unlisted": unlisted }),
    );
    type_line(&c, &uterm, "exit").await;
    wait_for_exit(&mut user_events, IO).await;
    j.guard(
        "it fires no hooks",
        !ulog.join("hooks.log").exists(),
        json!({ "hooks": lines(&ulog.join("hooks.log")).len() }),
    );
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;

    j.step("shutdown");
    let stopped = server.shutdown(&c).await;
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code(), "listening": stopped.still_listening }),
    );

    j.step("a hook against a dead server returns at once");
    let dead_env = vec![
        ("HYPRLAYER_AGENT_TOKEN".to_string(), token.clone()),
        (
            "HYPRLAYER_SOCKET".to_string(),
            sandbox.socket().display().to_string(),
        ),
    ];
    let payload = br#"{"session_id":"dead","last_assistant_message":"bye"}"#;
    let codex_dead = run_face(&["hook", "codex", "Stop"], &dead_env, payload).await;
    let claude_dead = run_face(&["hook", "claude", "Stop"], &dead_env, payload).await;
    j.guard(
        "codex and claude hooks exit 0 in under a second; codex still prints {}",
        codex_dead.code == Some(0)
            && codex_dead.stdout == "{}\n"
            && codex_dead.elapsed < Duration::from_secs(1)
            && claude_dead.code == Some(0)
            && claude_dead.stdout.is_empty()
            && claude_dead.elapsed < Duration::from_secs(1),
        json!({
            "codex": { "exit": codex_dead.code, "stdout": codex_dead.stdout, "underASecond": codex_dead.elapsed < Duration::from_secs(1) },
            "claude": { "exit": claude_dead.code, "stdout": claude_dead.stdout, "underASecond": claude_dead.elapsed < Duration::from_secs(1) },
        }),
    );
    // Accepts connections at the kernel and never answers: a hung server.
    let _hung = hyprlayer_e2e::wire::Listener::bind(&sandbox.root.join("tmp"), "hung")
        .expect("bind a hung socket");
    let hung_path = _hung.path().to_path_buf();
    let hung_env = vec![
        ("HYPRLAYER_AGENT_TOKEN".to_string(), token.clone()),
        (
            "HYPRLAYER_SOCKET".to_string(),
            hung_path.display().to_string(),
        ),
    ];
    let hung = run_face(&["hook", "codex", "Stop"], &hung_env, payload).await;
    j.guard(
        "against a hung server the 500 ms budget ends it, still exit 0 with {}",
        hung.code == Some(0)
            && hung.stdout == "{}\n"
            && hung.elapsed >= Duration::from_millis(450)
            && hung.elapsed < Duration::from_secs(2),
        json!({
            "exit": hung.code,
            "stdout": hung.stdout,
            "waitedForBudget": hung.elapsed >= Duration::from_millis(450),
            "underTwoSeconds": hung.elapsed < Duration::from_secs(2),
        }),
    );

    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_worktree_create() {
    let sandbox = Sandbox::new();
    let pty_claude = install(&sandbox, "pty-claude", PTY_CLAUDE);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let other = sandbox.fixture_repo("other", &[("README.md", "# other\n")]);
    let mut j = Journey::new("pty_claude_worktrees", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "Lead").await;
    let lead = text(&view, "/item/id");
    let lead_tree = text(&view, "/item/worktreePath");
    j.alias(&lead, "$LEAD");
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    let (launched, mut stream) = launch_pty(&c, &lead, "claude-code").await;
    let term = launched.terminal_id.clone();
    j.alias(&term, "$TERMINAL");
    j.alias(
        launched.provider_session_id.clone().unwrap_or_default(),
        "$SESSION",
    );
    let hooks = launch_log(&sandbox, &term).join("hooks.log");
    appears(&hooks).await;
    let worktree = |line: &str| {
        let (c, term, hooks) = (&c, &term, &hooks);
        let line = line.to_string();
        async move {
            let names = line.split_whitespace().skip(1).count();
            let before = count(hooks, "WorktreeCreate ");
            type_line(c, term, &line).await;
            eventually(IO, || count(hooks, "WorktreeCreate ") >= before + names).await;
        }
    };
    let active = async || {
        c.list_workstreams(project.clone(), false)
            .await
            .expect("list_workstreams")
            .into_iter()
            .map(|view| view.item)
            .collect::<Vec<_>>()
    };
    let fire = |event: &'static str, line: String| {
        let (c, term, hooks) = (&c, &term, &hooks);
        async move {
            let prefix = format!("{event} exit=");
            let before = count(hooks, &prefix);
            type_line(c, term, &line).await;
            eventually(IO, || count(hooks, &prefix) > before).await;
        }
    };
    let archived = |id: String| {
        let (c, project) = (&c, &project);
        async move {
            let gone = async || {
                !c.list_workstreams(project.clone(), false)
                    .await
                    .expect("list_workstreams")
                    .iter()
                    .any(|view| view.item.id == id)
            };
            let deadline = Instant::now() + IO;
            while !gone().await && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            gone().await
        }
    };

    j.step("at Full, a claude worktree is a workstream at its name's path");
    worktree("worktree foo").await;
    let (exit, foo) = created(&hooks, "foo");
    let rows = active().await;
    let row = rows.iter().find(|w| w.worktree_path == foo);
    // WHY: the move lands after the create's line, and Windows spawns the stub's shell steps slowly.
    let moved_in = eventually(IO, || lines(&hooks).contains(&format!("cwd {foo}"))).await;
    j.guard(
        "the hook prints the workstream's worktree, on its claude branch, nested under the lead, and claude moves in",
        exit == "0"
            && Path::new(&foo).ends_with("worktrees/demo/foo")
            && row.is_some_and(|w| {
                w.title == "foo"
                    && w.branch == "hyprlayer/claude/foo"
                    && w.worktree_mode == WorktreeMode::Isolated
                    && w.parent_workstream_id.as_deref() == Some(lead.as_str())
            })
            && moved_in,
        json!({
            "exit": exit,
            "path": foo,
            "branch": row.map(|w| w.branch.clone()),
            "nestedUnderLead": row.map(|w| w.parent_workstream_id.as_deref() == Some(lead.as_str())),
            "movedIn": moved_in,
        }),
    );

    j.step("the same name again finds the same worktree");
    worktree("worktree foo").await;
    let (exit, again) = created(&hooks, "foo");
    let named_foo = active().await.iter().filter(|w| w.title == "foo").count();
    j.guard(
        "the second create returns the first's path and adds no workstream",
        exit == "0" && again == foo && named_foo == 1,
        json!({ "exit": exit, "samePath": again == foo, "workstreamsNamedFoo": named_foo }),
    );

    j.step("three subagents at once get three workstreams");
    worktree("worktree agent-a1 agent-b2 agent-c3").await;
    let agents = ["agent-a1", "agent-b2", "agent-c3"].map(|name| created(&hooks, name));
    let rows = active().await;
    let mut paths: Vec<&str> = agents.iter().map(|(_, p)| p.as_str()).collect();
    paths.sort();
    paths.dedup();
    let all_rows = agents
        .iter()
        .all(|(_, p)| rows.iter().any(|w| &w.worktree_path == p));
    j.guard(
        "each create exits 0 with its own path, and each path is a workstream",
        agents.iter().all(|(exit, _)| exit == "0") && paths.len() == 3 && all_rows,
        json!({
            "exits": agents.iter().map(|(exit, _)| exit.clone()).collect::<Vec<_>>(),
            "distinctPaths": paths.len(),
            "allWorkstreams": all_rows,
        }),
    );

    j.step("a cwd in another repo gets claude's own layout there");
    let before = active().await.len();
    type_line(&c, &term, &format!("cd {}", other.display())).await;
    worktree("worktree bar").await;
    let (exit, bar) = created(&hooks, "bar");
    let after = active().await.len();
    let branch = sandbox.branch_exists(&other, "worktree-bar");
    j.guard(
        "the fallback is `<other>/.claude/worktrees/bar` on `worktree-bar`, with no workstream",
        exit == "0"
            && Path::new(&bar).ends_with("other/.claude/worktrees/bar")
            && branch
            && after == before,
        json!({ "exit": exit, "path": bar, "branch": branch, "workstreamsAdded": after - before }),
    );

    j.step("a name recreated after its archive takes the next free slug");
    type_line(&c, &term, &format!("cd {lead_tree}")).await;
    let old = active()
        .await
        .into_iter()
        .find(|w| w.title == "foo")
        .expect("foo's workstream");
    c.archive_workstream(old.id.clone(), true)
        .await
        .expect("archive foo");
    worktree("worktree foo").await;
    let (exit, recreated) = created(&hooks, "foo");
    let row = active()
        .await
        .into_iter()
        .find(|w| w.worktree_path == recreated);
    j.guard(
        "the create lands at `foo-2` on `claude/foo-2`: the archived row keeps slug `foo` and its branch",
        exit == "0"
            && Path::new(&recreated).ends_with("worktrees/demo/foo-2")
            && row
                .as_ref()
                .is_some_and(|w| w.id != old.id && w.branch == "hyprlayer/claude/foo-2"),
        json!({ "exit": exit, "path": recreated, "branch": row.as_ref().map(|w| w.branch.clone()) }),
    );

    j.step("WorktreeRemove archives the workstream");
    let foo_2 = row.expect("foo-2's workstream").id;
    fire("WorktreeRemove", "worktree-remove".into()).await;
    let gone = archived(foo_2).await;
    let kept = Path::new(&project).join("archived-contexts").join("foo-2");
    j.guard(
        "the row leaves the active list and its worktree moves under `archived-contexts/`",
        gone && !Path::new(&recreated).exists() && kept.is_dir(),
        json!({ "archived": gone, "worktreeMoved": !Path::new(&recreated).exists(), "archiveKept": kept.is_dir() }),
    );

    j.step("a subagent that changed its worktree keeps its workstream");
    let id_of = |rows: &[hyprlayer_core::models::Workstream], name: &str| {
        rows.iter().find(|w| w.title == name).map(|w| w.id.clone())
    };
    let rows = active().await;
    let (a1, b2, c3) = (
        id_of(&rows, "agent-a1"),
        id_of(&rows, "agent-b2"),
        id_of(&rows, "agent-c3"),
    );
    let before = rows.len();
    fire("SubagentStop", "subagent-stop b2 dirty".into()).await;
    sandbox.git(
        Path::new(&agents[2].1),
        &[
            "commit",
            "--allow-empty",
            "--quiet",
            "--message",
            "subagent work",
        ],
    );
    fire("SubagentStop", "subagent-stop c3".into()).await;
    fire("SubagentStop", "subagent-stop zz".into()).await;
    fire("SubagentStop", "subagent-stop a1".into()).await;
    let clean_gone = archived(a1.expect("agent-a1's workstream")).await;
    let rows = active().await;
    let still = |id: &Option<String>| rows.iter().any(|w| Some(&w.id) == id.as_ref());
    j.guard(
        "a written file and a commit each keep the workstream, and an unknown agent changes nothing",
        still(&b2) && still(&c3) && rows.len() == before - 1,
        json!({ "dirtyKept": still(&b2), "committedKept": still(&c3), "workstreamsRemoved": before - rows.len() }),
    );
    j.guard(
        "the subagent that changed nothing has its workstream archived",
        clean_gone,
        json!({ "archived": clean_gone }),
    );

    j.step("the parent lists its active children with their changed files");
    let mut children = c
        .list_child_workstreams(lead)
        .await
        .expect("list_child_workstreams");
    // Created at the same instant, so their list order varies.
    children.sort_by(|a, b| a.title.cmp(&b.title));
    let changed = |name: &str| {
        children
            .iter()
            .find(|w| w.title == name)
            .map(|w| w.changed_files.clone())
    };
    j.guard(
        "the dirty subagent's child names its written file, the committed one names none, and the archived one is gone",
        changed("agent-b2") == Some(vec!["changed.txt".to_string()])
            && changed("agent-c3") == Some(Vec::new())
            && changed("agent-a1").is_none(),
        json!({ "children": children.iter().map(|w| json!({ "title": w.title, "changedFiles": w.changed_files })).collect::<Vec<_>>() }),
    );

    j.step("a restored claude workstream answers its name again");
    worktree("worktree baz").await;
    let (_, baz) = created(&hooks, "baz");
    let baz_id = active()
        .await
        .into_iter()
        .find(|w| w.worktree_path == baz)
        .expect("baz's workstream")
        .id;
    c.archive_workstream(baz_id.clone(), true)
        .await
        .expect("archive baz");
    c.restore_workstream(baz_id.clone(), None)
        .await
        .expect("restore baz");
    let before = c
        .list_workstreams(project.clone(), true)
        .await
        .expect("list_workstreams")
        .len();
    worktree("worktree baz").await;
    let (exit, again) = created(&hooks, "baz");
    let after = c
        .list_workstreams(project.clone(), true)
        .await
        .expect("list_workstreams")
        .len();
    let answered = active()
        .await
        .into_iter()
        .find(|w| w.worktree_path == again)
        .map(|w| w.id);
    j.guard(
        "the create after the restore returns baz's original path and adds no workstream",
        exit == "0"
            && again == baz
            && answered.as_deref() == Some(baz_id.as_str())
            && after == before,
        json!({
            "exit": exit,
            "path": again,
            "samePath": again == baz,
            "sameWorkstream": answered.as_deref() == Some(baz_id.as_str()),
            "workstreamsAdded": after - before,
        }),
    );
    fire("WorktreeRemove", "worktree-remove".into()).await;
    let removed = archived(baz_id).await;
    j.guard(
        "WorktreeRemove archives the restored workstream",
        removed,
        json!({ "archived": removed }),
    );

    j.step("at Read, claude makes its own worktree");
    set_level(&mut j, &c, AgentControlLevel::Read).await;
    type_line(&c, &term, &format!("cd {lead_tree}")).await;
    let before = active().await.len();
    worktree("worktree foo").await;
    let (exit, native) = created(&hooks, "foo");
    let after = active().await.len();
    j.guard(
        "the hook prints `<cwd>/.claude/worktrees/foo` and no workstream is added",
        exit == "0"
            && Path::new(&native) == Path::new(&lead_tree).join(".claude/worktrees/foo")
            && after == before,
        json!({ "exit": exit, "path": native, "workstreamsAdded": after - before }),
    );
    fire("WorktreeRemove", "worktree-remove".into()).await;
    let lead_repo = Path::new(&lead_tree);
    let branch = sandbox.branch_exists(lead_repo, "worktree-foo");
    j.guard(
        "WorktreeRemove of claude's own worktree removes it and its merged branch",
        !Path::new(&native).exists() && !branch,
        json!({ "worktreeLeft": Path::new(&native).exists(), "branchLeft": branch }),
    );
    type_line(&c, &term, "exit").await;
    wait_for_exit(&mut stream, IO).await;

    j.step("with the server gone, the hook still makes a worktree at once");
    let token = env_var(&agent_env(&sandbox, &term), "HYPRLAYER_AGENT_TOKEN").to_string();
    server.shutdown(&c).await;
    // WHY: with no PATH, Windows finds no git, where Unix falls back to /usr/bin.
    let path_var = std::env::var("PATH").unwrap_or_default();
    let dead_env = vec![
        ("PATH".to_string(), path_var),
        ("HYPRLAYER_AGENT_TOKEN".to_string(), token),
        (
            "HYPRLAYER_SOCKET".to_string(),
            sandbox.socket().display().to_string(),
        ),
    ];
    let payload = json!({ "session_id": "dead", "cwd": repo, "name": "dead" }).to_string();
    let dead = run_face(
        &["hook", "claude", "WorktreeCreate"],
        &dead_env,
        payload.as_bytes(),
    )
    .await;
    let path = dead.stdout.trim();
    j.guard(
        "it prints `<repo>/.claude/worktrees/dead` and exits 0 in under a second",
        dead.code == Some(0)
            && Path::new(path).ends_with("demo/.claude/worktrees/dead")
            && Path::new(path).is_dir()
            && dead.elapsed < Duration::from_secs(1),
        json!({
            "exit": dead.code,
            "path": path,
            "underASecond": dead.elapsed < Duration::from_secs(1),
        }),
    );

    j.finish();
}

fn created(hooks: &Path, name: &str) -> (String, String) {
    let prefix = format!("WorktreeCreate {name} exit=");
    lines(hooks)
        .iter()
        .rev()
        .find_map(|line| {
            let (exit, path) = line.strip_prefix(&prefix)?.split_once(" path=")?;
            Some((exit.to_string(), path.to_string()))
        })
        .unwrap_or_default()
}

/// `PtyAgentChanged`s for `terminal` until `stop` matches one, or `IO` passes.
async fn changes_until(
    rx: &mut Receiver<RuntimeEvent>,
    terminal: &str,
    stop: impl Fn(&Change) -> bool,
) -> Vec<Change> {
    let events = events_until(rx, IO, |e| change_of(e, terminal).is_some_and(|c| stop(&c))).await;
    changes_in(&events, terminal)
}

/// Every `PtyAgentChanged` for `terminal` over `within`.
async fn changes_within(
    rx: &mut Receiver<RuntimeEvent>,
    terminal: &str,
    within: Duration,
) -> Vec<Change> {
    changes_in(&events_until(rx, within, |_| false).await, terminal)
}

// WHY: a codex on its app-server can say idle again while it launches: its composer, its settings and its
// SessionStart each change what it reports.
#[cfg(unix)]
async fn first_turn(rx: &mut Receiver<RuntimeEvent>, terminal: &str) -> Vec<RuntimeEvent> {
    let idle = |e: &RuntimeEvent| change_of(e, terminal).map(|c| c.state == PtyAgentState::Idle);
    let mut events = events_until(rx, IO, |e| idle(e) == Some(false)).await;
    events.retain(|e| idle(e) != Some(true));
    events.extend(events_until(rx, IO, |e| idle(e) == Some(true)).await);
    events
}

fn changes_in(events: &[RuntimeEvent], terminal: &str) -> Vec<Change> {
    events
        .iter()
        .filter_map(|e| change_of(e, terminal))
        .collect()
}

fn change_of(event: &RuntimeEvent, terminal: &str) -> Option<Change> {
    match event {
        RuntimeEvent::PtyAgentChanged {
            terminal_id,
            state,
            provider_session_id,
            activity,
            last_reply,
            ..
        } if terminal_id == terminal => Some(Change {
            state: *state,
            provider: provider_session_id.clone(),
            activity: activity.clone(),
            last_reply: last_reply.clone(),
        }),
        _ => None,
    }
}

/// The state sequence with repeats collapsed: activity-only changes are throttled, so their count varies.
fn states(changes: &[Change]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for change in changes {
        let state = json!(change.state).as_str().unwrap_or_default().to_string();
        if out.last() != Some(&state) {
            out.push(state);
        }
    }
    out
}

fn count(path: &Path, prefix: &str) -> usize {
    lines(path).iter().filter(|l| l.starts_with(prefix)).count()
}

fn sorted(items: &[&str]) -> Vec<String> {
    let mut items: Vec<String> = items.iter().map(|s| s.to_string()).collect();
    items.sort();
    items
}

async fn pty_agent(j: &mut Journey, c: &RpcClient, ws: &str, terminal: &str) -> Value {
    let agents = j
        .call(
            c,
            Request::ListPtyAgents {
                workstream_id: Some(ws.to_string()),
            },
        )
        .await
        .expect("list_pty_agents");
    agents
        .as_array()
        .and_then(|a| a.iter().find(|a| a["terminalId"] == json!(terminal)))
        .cloned()
        .unwrap_or(Value::Null)
}

async fn listed_ids(c: &RpcClient, ws: &str) -> Vec<String> {
    c.list_pty_agents(Some(ws.to_string()))
        .await
        .expect("list_pty_agents")
        .into_iter()
        .map(|a| a.terminal_id)
        .collect()
}

async fn gone_from_list(c: &RpcClient, ws: &str, terminal: &str) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        if !listed_ids(c, ws).await.iter().any(|t| t == terminal) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// `announce_agent(token)`'s error, each try on a throwaway connection; revocation trails the exit.
async fn announce_refused(server: &Server, token: &str) -> (String, String) {
    let deadline = tokio::time::Instant::now() + IO;
    loop {
        let probe = server.connect().await;
        drop(probe.take_events());
        match probe.announce_agent(token.to_string()).await {
            Err(e) => return (e.code, e.message),
            Ok(_) if tokio::time::Instant::now() >= deadline => {
                return ("accepted".into(), String::new());
            }
            Ok(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

fn stage_server_in(sandbox: &Sandbox, folder: &str) -> std::path::PathBuf {
    let dir = sandbox.root.join(folder);
    std::fs::create_dir_all(&dir).expect("create the spaced server dir");
    let bin = hyprlayer_e2e::server_binary();
    let dst = dir.join(bin.file_name().expect("the server's name"));
    std::fs::hard_link(bin, &dst)
        .or_else(|_| hyprlayer_core::process::copy_executable(bin, &dst))
        .expect("stage the server binary");
    dst
}

/// What a hooked codex argv holds, per pair, without its token-bearing values.
fn codex_argv(argv: &[String], ctl: &Path) -> Value {
    let pairs: Vec<&str> = argv
        .chunks(2)
        .filter(|pair| pair[0] == "-c" && pair.len() == 2)
        .map(|pair| pair[1].as_str())
        .collect();
    let mcp = pairs
        .iter()
        .filter(|p| p.starts_with("mcp_servers.hyprlayer."))
        .count()
        == 5
        && argv.len() >= 10
        && argv[..10]
            .chunks(2)
            .all(|p| p[1].starts_with("mcp_servers.hyprlayer."));
    let hooks: Vec<(String, bool)> = pairs
        .iter()
        .filter_map(|p| p.strip_prefix("hooks."))
        .filter_map(|p| p.split_once('='))
        .map(|(event, value)| {
            let command = if cfg!(windows) {
                format!(
                    "command='''& '{}' hook codex {event}'''",
                    ctl.to_string_lossy().replace('\'', "''")
                )
            } else {
                format!(
                    "command=''''{}' hook codex {event}'''",
                    ctl.to_string_lossy().replace('\'', "'\\''")
                )
            };
            (event.to_string(), value.contains(&command))
        })
        .collect();
    let mut events: Vec<String> = hooks.iter().map(|(e, _)| e.clone()).collect();
    events.sort();
    json!({
        "mcp": mcp,
        "events": events,
        "commandsRunCtl": !hooks.is_empty() && hooks.iter().all(|(_, ok)| *ok),
        "planTool": pairs.contains(&"tools.update_plan.enabled=true"),
        "endsWithTrustBypass": argv.last().map(String::as_str) == Some("--dangerously-bypass-hook-trust"),
    })
}

/// The `mcp_servers.hyprlayer.args` value in a codex argv.
fn mcp_args(argv: &[String]) -> String {
    argv.iter()
        .find_map(|a| a.strip_prefix("mcp_servers.hyprlayer.args="))
        .unwrap_or_default()
        .to_string()
}

async fn whoami(mcp: &mut McpDriver) -> Value {
    serde_json::from_str(&tool_text(&mcp.call("whoami", json!({})).await)).unwrap_or(Value::Null)
}

async fn start_codex(
    j: &mut Journey,
    c: &RpcClient,
    ws: &str,
    mode: PermissionMode,
) -> (
    String,
    hyprlayer_server::client::EventStream<hyprlayer_core::SessionEvent>,
) {
    let (session, _prompt, _stream_id, events) = c
        .start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            "E2E_CODEX".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                permission_mode: Some(mode),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.alias(&session.id, "$CODEX_SESSION");
    j.call(
        c,
        Request::LaunchAndConverse {
            session_id: session.id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    (session.id, events)
}

// windows: CodexRemote uses a unix:// app-server socket, so Codex PTY runs embedded on Windows
#[cfg(unix)]
const PTY_CODEX_REMOTE: &str = r#"#!/usr/bin/env python3
import base64, hashlib, json, os, re, select, socket, struct, subprocess, sys, time

args = sys.argv[1:]
if args[:1] == ["--version"]:
    print("codex-cli 0.180.0")
    sys.exit(0)
if args[:1] == ["--help"]:
    print("  --remote <ADDR> unix://PATH")
    sys.exit(0)
if args[:2] == ["app-server", "--help"]:
    print("  --listen <URL> unix://PATH")
    sys.exit(0)

base = os.path.join(os.path.dirname(os.path.abspath(sys.argv[0])), "..", "agent-control")
os.makedirs(base, exist_ok=True)
tid = os.environ.get("HYPRLAYER_TERMINAL_ID", "codex-remote")
log_dir = os.path.join(base, tid)
os.makedirs(log_dir, exist_ok=True)

def ws_send(conn, payload):
    data = json.dumps(payload).encode("utf-8")
    n = len(data)
    if n < 126:
        hdr = bytes([0x81, n])
    elif n < 65536:
        hdr = struct.pack("!BBH", 0x81, 126, n)
    else:
        hdr = struct.pack("!BBQ", 0x81, 127, n)
    conn.sendall(hdr + data)

def ws_recv_frame(conn):
    def read_exact(k):
        buf = b""
        while len(buf) < k:
            chunk = conn.recv(k - len(buf))
            if not chunk:
                return None
            buf += chunk
        return buf
    h = read_exact(2)
    if not h:
        return None
    opcode = h[0] & 0x0f
    masked = (h[1] & 0x80) != 0
    ln = h[1] & 0x7f
    if ln == 126:
        ln = struct.unpack("!H", read_exact(2))[0]
    elif ln == 127:
        ln = struct.unpack("!Q", read_exact(8))[0]
    mask = read_exact(4) if masked else b""
    body = read_exact(ln)
    if body is None:
        return None
    if masked:
        body = bytes(b ^ mask[i % 4] for i, b in enumerate(body))
    if opcode == 8:
        return None
    if opcode == 9:
        conn.sendall(bytes([0x8a, len(body)]) + body)
        return ""
    return body.decode("utf-8", errors="replace")

if args[:1] == ["app-server"]:
    sock_path = None
    hooks = {}
    i = 1
    while i < len(args):
        if args[i] == "--listen" and i + 1 < len(args):
            sock_path = args[i + 1].removeprefix("unix://")
            i += 2
        elif args[i] == "-c" and i + 1 < len(args):
            m = re.match(r"hooks\.([^=]+)=.*command='''(.+)'''\}\]\}\]$", args[i + 1])
            if m:
                hooks[m.group(1)] = m.group(2)
            i += 2
        else:
            i += 1
    if os.path.exists(sock_path):
        os.unlink(sock_path)
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(sock_path)
    srv.listen(4)
    conn, _ = srv.accept()
    req = b""
    while b"\r\n\r\n" not in req:
        req += conn.recv(4096)
    m = re.search(rb"Sec-WebSocket-Key:\s*([^\r\n]+)", req, re.I)
    accept = base64.b64encode(hashlib.sha1(m.group(1).strip() + b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest()).decode()
    conn.sendall(
        f"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n".encode()
    )
    def read_configured_reviewer():
        home = os.environ.get("CODEX_HOME") or os.path.join(os.environ.get("HOME", ""), ".codex")
        cfg = os.path.join(home, "config.toml")
        if os.path.exists(cfg):
            m_cfg = re.search(r'^\s*approvals_reviewer\s*=\s*"([^"]+)"', open(cfg).read(), re.M)
            if m_cfg:
                return m_cfg.group(1)
        return None

    configured_reviewer = read_configured_reviewer()
    thread_id = "codex-remote-thread"
    reviewer = configured_reviewer or "auto_review"
    resumed = False
    overlap_resolved = set()
    cmd_file = os.path.join(log_dir, "remote.cmds")
    cmd_pos = 0
    open(os.path.join(log_dir, "remote.ready"), "w").close()

    def run_hook(ev, extra):
        cmd = hooks.get(ev)
        if not cmd:
            return
        payload = {"session_id": thread_id, "turn_id": "turn-r1", "hook_event_name": ev}
        payload.update(extra)
        subprocess.run(cmd, input=json.dumps(payload).encode(), shell=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def drain_ws():
        global resumed, reviewer
        while True:
            r, _, _ = select.select([conn], [], [], 0.02)
            if not r:
                return
            text = ws_recv_frame(conn)
            if text is None:
                sys.exit(0)
            if not text:
                continue
            msg = json.loads(text)
            if "id" in msg and "method" not in msg:
                if msg["id"] == 9003:
                    ws_send(conn, {"method": "serverRequest/resolved", "params": {"threadId": thread_id, "requestId": 9003}})
                    run_hook("PostToolUse", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                    run_hook("Stop", {"last_assistant_message": "done: lead-answered"})
                elif msg["id"] == 9020:
                    ws_send(conn, {"method": "serverRequest/resolved", "params": {"threadId": thread_id, "requestId": 9020}})
                    run_hook("PostToolUse", {"tool_name": "Bash", "tool_input": {"command": "echo root"}})
                    overlap_resolved.add(9020)
                    if {9020, 9021}.issubset(overlap_resolved):
                        run_hook("Stop", {"last_assistant_message": "done: overlap"})
                elif msg["id"] == 9021:
                    ws_send(conn, {"method": "serverRequest/resolved", "params": {"threadId": "kid-thread", "requestId": 9021}})
                    run_hook("PostToolUse", {"tool_name": "Bash", "tool_input": {"command": "echo kid"}, "agent_id": "kid-thread", "agent_type": "default"})
                    overlap_resolved.add(9021)
                    if {9020, 9021}.issubset(overlap_resolved):
                        run_hook("Stop", {"last_assistant_message": "done: overlap"})
                continue
            if "id" not in msg or "method" not in msg:
                continue
            mid, method = msg["id"], msg["method"]
            if method == "initialize":
                ws_send(conn, {"id": mid, "result": {}})
            elif method == "config/read":
                ws_send(conn, {"id": mid, "result": {"config": {"approvals_reviewer": configured_reviewer}}})
            elif method == "configRequirements/read":
                ws_send(conn, {"id": mid, "result": {"requirements": None}})
            elif method == "thread/settings/update":
                new_rev = msg.get("params", {}).get("approvalsReviewer")
                if new_rev:
                    reviewer = new_rev
                    ws_send(conn, {"method": "thread/settings/updated", "params": {"threadId": thread_id, "threadSettings": {"approvalsReviewer": reviewer, "approvalPolicy": "on-request", "sandboxPolicy": {"type": "workspaceWrite"}}}})
                ws_send(conn, {"id": mid, "result": {}})
            elif method == "thread/loaded/list":
                ws_send(conn, {"id": mid, "result": {"data": [thread_id]}})
            elif method == "thread/resume":
                resumed = True
                ws_send(conn, {"id": mid, "result": {
                    "thread": {"id": thread_id},
                    "model": "gpt-5.6-luna",
                    "approvalPolicy": "on-request",
                    "approvalsReviewer": reviewer,
                    "sandbox": {"type": "workspaceWrite"},
                }})
            else:
                ws_send(conn, {"id": mid, "result": {}})

    while True:
        drain_ws()
        if os.path.exists(cmd_file):
            with open(cmd_file, "r") as f:
                f.seek(cmd_pos)
                lines = f.readlines()
                cmd_pos = f.tell()
            for raw in lines:
                cmd = raw.strip()
                if not cmd:
                    continue
                if cmd == "start":
                    ws_send(conn, {"method": "thread/started", "params": {"thread": {"id": thread_id, "ephemeral": False, "parentThreadId": None}}})
                    run_hook("SessionStart", {"source": "startup"})
                    ws_send(conn, {"method": "thread/status/changed", "params": {"threadId": thread_id, "status": {"type": "active", "activeFlags": []}}})
                    deadline = time.time() + 10
                    while not resumed and time.time() < deadline:
                        drain_ws()
                elif cmd == "reviewer-ask":
                    run_hook("UserPromptSubmit", {"prompt": "reviewer-ask"})
                    run_hook("PreToolUse", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                    run_hook("PermissionRequest", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                    if reviewer in ("auto_review", "guardian_subagent"):
                        ws_send(conn, {"method": "item/autoApprovalReview/started", "params": {"threadId": thread_id, "turnId": "turn-r1", "reviewId": "r-rev"}})
                        time.sleep(0.2)
                        ws_send(conn, {"method": "item/autoApprovalReview/completed", "params": {"threadId": thread_id, "turnId": "turn-r1", "reviewId": "r-rev", "review": {"status": "approved"}}})
                        run_hook("PostToolUse", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                        run_hook("Stop", {"last_assistant_message": "done: remote-auto-default"})
                    else:
                        ws_send(conn, {"id": 9030, "method": "item/commandExecution/requestApproval", "params": {"threadId": thread_id, "turnId": "turn-r1", "itemId": "item-30", "command": "/bin/zsh -lc 'rm -rf build'"}})
                elif cmd == "resolve-reviewer-ask":
                    ws_send(conn, {"method": "serverRequest/resolved", "params": {"threadId": thread_id, "requestId": 9030}})
                    run_hook("PostToolUse", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                    run_hook("Stop", {"last_assistant_message": "done: remote-user-default"})
                elif cmd == "auto-settle":
                    run_hook("UserPromptSubmit", {"prompt": "auto-settle"})
                    run_hook("PreToolUse", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                    run_hook("PermissionRequest", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                    ws_send(conn, {"method": "item/autoApprovalReview/started", "params": {"threadId": thread_id, "turnId": "turn-r1", "reviewId": "r1"}})
                    time.sleep(0.25)
                    ws_send(conn, {"method": "item/autoApprovalReview/completed", "params": {"threadId": thread_id, "turnId": "turn-r1", "reviewId": "r1", "review": {"status": "approved"}}})
                    run_hook("PostToolUse", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                    run_hook("Stop", {"last_assistant_message": "done: remote-auto"})
                elif cmd == "late-handover-review":
                    run_hook("UserPromptSubmit", {"prompt": "late-handover"})
                    run_hook("PreToolUse", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                    run_hook("PermissionRequest", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                    ws_send(conn, {"method": "item/autoApprovalReview/started", "params": {"threadId": thread_id, "turnId": "turn-r1", "reviewId": "r2"}})
                elif cmd == "late-handover-request":
                    ws_send(conn, {"method": "item/autoApprovalReview/completed", "params": {"threadId": thread_id, "turnId": "turn-r1", "reviewId": "r2", "review": {"status": "aborted"}}})
                    ws_send(conn, {"id": 9001, "method": "item/commandExecution/requestApproval", "params": {"threadId": thread_id, "turnId": "turn-r1", "itemId": "item-1", "command": "/bin/zsh -lc 'rm -rf build'"}})
                elif cmd == "child-late-handover":
                    run_hook("UserPromptSubmit", {"prompt": "child-late-handover"})
                    run_hook("PreToolUse", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                    run_hook("PermissionRequest", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                    ws_send(conn, {"method": "item/autoApprovalReview/started", "params": {"threadId": thread_id, "turnId": "turn-r1", "reviewId": "r3"}})
                    time.sleep(0.25)
                    ws_send(conn, {"method": "item/autoApprovalReview/completed", "params": {"threadId": thread_id, "turnId": "turn-r1", "reviewId": "r3", "review": {"status": "aborted"}}})
                    ws_send(conn, {"id": 9003, "method": "item/commandExecution/requestApproval", "params": {"threadId": thread_id, "turnId": "turn-r1", "itemId": "item-3", "command": "/bin/zsh -lc 'rm -rf build'"}})
                elif cmd == "kid-ask":
                    run_hook("UserPromptSubmit", {"prompt": "kid-ask"})
                    run_hook("PreToolUse", {"tool_name": "Bash", "tool_input": {"command": "touch kid-file"}, "agent_id": "kid-thread", "agent_type": "default"})
                    run_hook("PermissionRequest", {"tool_name": "Bash", "tool_input": {"command": "touch kid-file"}, "agent_id": "kid-thread", "agent_type": "default"})
                    ws_send(conn, {"id": 9010, "method": "item/commandExecution/requestApproval", "params": {"threadId": "kid-thread", "turnId": "turn-k", "itemId": "item-k", "command": "/bin/zsh -lc 'touch kid-file'"}})
                elif cmd == "resolve-kid":
                    ws_send(conn, {"method": "serverRequest/resolved", "params": {"threadId": "kid-thread", "requestId": 9010}})
                    run_hook("PostToolUse", {"tool_name": "Bash", "tool_input": {"command": "touch kid-file"}, "agent_id": "kid-thread", "agent_type": "default"})
                    run_hook("Stop", {"last_assistant_message": "done: kid-ask"})
                elif cmd == "overlap-asks":
                    overlap_resolved.clear()
                    run_hook("UserPromptSubmit", {"prompt": "overlap-asks"})
                    run_hook("PreToolUse", {"tool_name": "Bash", "tool_input": {"command": "echo root"}})
                    run_hook("PermissionRequest", {"tool_name": "Bash", "tool_input": {"command": "echo root"}})
                    ws_send(conn, {"id": 9020, "method": "item/commandExecution/requestApproval", "params": {"threadId": thread_id, "turnId": "turn-o1", "itemId": "item-o1", "command": "/bin/zsh -lc 'echo root'"}})
                    run_hook("PreToolUse", {"tool_name": "Bash", "tool_input": {"command": "echo kid"}, "agent_id": "kid-thread", "agent_type": "default"})
                    run_hook("PermissionRequest", {"tool_name": "Bash", "tool_input": {"command": "echo kid"}, "agent_id": "kid-thread", "agent_type": "default"})
                    ws_send(conn, {"id": 9021, "method": "item/commandExecution/requestApproval", "params": {"threadId": "kid-thread", "turnId": "turn-o2", "itemId": "item-o2", "command": "/bin/zsh -lc 'echo kid'"}})
                elif cmd == "resolve":
                    ws_send(conn, {"method": "serverRequest/resolved", "params": {"threadId": thread_id, "requestId": 9001}})
                    run_hook("PostToolUse", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                    run_hook("Stop", {"last_assistant_message": "done: remote-handover"})
                elif cmd == "switch-user":
                    reviewer = "user"
                    ws_send(conn, {"method": "thread/settings/updated", "params": {"threadId": thread_id, "threadSettings": {"approvalsReviewer": "user", "approvalPolicy": "on-request", "sandboxPolicy": {"type": "workspaceWrite"}}}})
                    time.sleep(0.1)
                    run_hook("UserPromptSubmit", {"prompt": "user-ask"})
                    run_hook("PreToolUse", {"tool_name": "Bash", "tool_input": {"command": "sleep 300"}})
                    run_hook("PermissionRequest", {"tool_name": "Bash", "tool_input": {"command": "sleep 300"}})
                    ws_send(conn, {"id": 9002, "method": "item/commandExecution/requestApproval", "params": {"threadId": thread_id, "turnId": "turn-r1", "itemId": "item-2", "command": "/bin/zsh -lc 'sleep 300'"}})
                elif cmd == "resolve-user-running":
                    ws_send(conn, {"method": "serverRequest/resolved", "params": {"threadId": thread_id, "requestId": 9002}})
                elif cmd == "finish-user":
                    run_hook("PostToolUse", {"tool_name": "Bash", "tool_input": {"command": "sleep 300"}})
                    run_hook("Stop", {"last_assistant_message": "done: remote-user-allow"})
                elif cmd == "user-decline-ask":
                    run_hook("UserPromptSubmit", {"prompt": "user-decline"})
                    run_hook("PreToolUse", {"tool_name": "Bash", "tool_input": {"command": "sleep 300"}})
                    run_hook("PermissionRequest", {"tool_name": "Bash", "tool_input": {"command": "sleep 300"}})
                    ws_send(conn, {"id": 9004, "method": "item/commandExecution/requestApproval", "params": {"threadId": thread_id, "turnId": "turn-r2", "itemId": "item-4", "command": "/bin/zsh -lc 'sleep 300'"}})
                elif cmd == "resolve-user-decline":
                    ws_send(conn, {"method": "serverRequest/resolved", "params": {"threadId": thread_id, "requestId": 9004}})
                    run_hook("PreToolUse", {"tool_name": "Bash", "tool_input": {"command": "ls"}})
                    run_hook("PostToolUse", {"tool_name": "Bash", "tool_input": {"command": "ls"}})
                elif cmd == "stop-user-decline":
                    run_hook("Stop", {"last_assistant_message": "done: remote-user-decline"})
                elif cmd == "guardian-alias":
                    reviewer = "guardian_subagent"
                    ws_send(conn, {"method": "thread/settings/updated", "params": {"threadId": thread_id, "threadSettings": {"approvalsReviewer": "guardian_subagent", "approvalPolicy": "on-request", "sandboxPolicy": {"type": "workspaceWrite"}}}})
                    time.sleep(0.1)
                    run_hook("UserPromptSubmit", {"prompt": "guardian-alias"})
                    run_hook("PreToolUse", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                    run_hook("PermissionRequest", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                    time.sleep(0.2)
                    run_hook("PostToolUse", {"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})
                    run_hook("Stop", {"last_assistant_message": "done: remote-guardian"})
                elif cmd == "exit":
                    run_hook("SessionEnd", {"reason": "exit"})
                    sys.exit(0)
        time.sleep(0.02)

cmd_file = os.path.join(log_dir, "remote.cmds")
deadline = time.time() + 10
while not os.path.exists(os.path.join(log_dir, "remote.ready")) and time.time() < deadline:
    time.sleep(0.05)
sys.stdout.write("\x1b[2J\x1b[H\u203a ")
sys.stdout.flush()
with open(cmd_file, "a") as f:
    f.write("start\n")
    f.flush()
for line in sys.stdin:
    cmd = line.replace("\x1b[200~", "").replace("\x1b[201~", "").strip()
    if not cmd:
        continue
    with open(cmd_file, "a") as f:
        f.write(cmd + "\n")
        f.flush()
    if cmd == "exit":
        time.sleep(0.2)
        sys.exit(0)
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_auto_review_asks() {
    let sandbox = Sandbox::new();
    let codex = sandbox.stage_tool("codex", PTY_CODEX);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("codex_auto_review_asks", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let mut rx = c.take_events().expect("runtime events");
    j.call(
        &c,
        Request::AnnounceClient {
            client_id: "desktop-a".into(),
            device: "device-a".into(),
            capabilities: TARGETED_EVENTS.iter().map(|k| k.to_string()).collect(),
        },
    )
    .await
    .expect("announce_client");
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "Codex auto review").await;
    let ws = text(&view, "/item/id");
    set_engine(&mut j, &c, "codex", &codex, &[]).await;

    j.step("embedded codex: auto_review ask settled by codex never asks or notifies");
    let (launched, mut codex_events) = launch_pty(&c, &ws, "codex").await;
    let term = launched.terminal_id.clone();
    j.alias(&term, "$EMBEDDED_CODEX");
    changes_until(&mut rx, &term, |c| c.state == PtyAgentState::Idle).await;
    type_line(&c, &term, "auto-settle").await;
    let seen = changes_until(&mut rx, &term, |c| c.state == PtyAgentState::Idle).await;
    let settled_states = states(&seen);
    let settled_reply = seen.last().and_then(|c| c.last_reply.clone());
    j.guard(
        "auto_review ask stays working until idle with no awaiting_permission",
        settled_states == ["working", "idle"]
            && settled_reply.as_deref() == Some("done: auto-settled"),
        json!({ "states": settled_states, "lastReply": settled_reply }),
    );

    j.step("embedded codex: late handover to the person raises awaiting_permission");
    let hooks = launch_log(&sandbox, &term).join("hooks.log");
    let asked = count(&hooks, "PermissionRequest");
    type_line(&c, &term, "auto-handover-review").await;
    let asks = eventually(IO, || count(&hooks, "PermissionRequest") > asked).await;
    let during_review = changes_within(&mut rx, &term, Duration::from_secs(1)).await;
    let review_states = states(&during_review);
    type_line(&c, &term, "auto-handover-dialog").await;
    let seen = changes_until(&mut rx, &term, |c| {
        c.state == PtyAgentState::AwaitingPermission
    })
    .await;
    let handover_states = states(&seen);
    type_line(&c, &term, "approve-clear").await;
    let cleared = changes_until(&mut rx, &term, |c| c.state == PtyAgentState::Idle).await;
    let cleared_states = states(&cleared);
    j.guard(
        "stays working while reviewing, enters awaiting_permission once the dialog shows, and returns to idle once approved",
        asks && review_states == ["working"]
            && handover_states == ["awaiting_permission"]
            && cleared_states == ["working", "idle"],
        json!({ "review": review_states, "handover": handover_states, "cleared": cleared_states }),
    );

    let asking = |c: &Change| c.state == PtyAgentState::AwaitingPermission;
    let working = |c: &Change| c.state == PtyAgentState::Working;
    let quiet = Duration::from_secs(1);

    j.step("embedded codex: of three calls under review, each one handed to the person asks");
    let asked = count(&hooks, "PermissionRequest");
    type_line(&c, &term, "three-reviewed").await;
    let reviewed = eventually(IO, || count(&hooks, "PermissionRequest") == asked + 3).await;
    type_line(&c, &term, "dialog-two").await;
    let first = states(&changes_until(&mut rx, &term, asking).await);
    type_line(&c, &term, "one-ends").await;
    let another_ended = states(&changes_within(&mut rx, &term, quiet).await);
    type_line(&c, &term, "allow-two").await;
    let allowed = states(&changes_until(&mut rx, &term, working).await);
    type_line(&c, &term, "dialog-three").await;
    let second = states(&changes_until(&mut rx, &term, asking).await);
    type_line(&c, &term, "allow-three").await;
    let ended = states(&changes_until(&mut rx, &term, |c| c.state == PtyAgentState::Idle).await);
    j.guard(
        "asks for each dialog, once, and goes back to working when it is answered",
        reviewed
            && first == ["working", "awaiting_permission"]
            && another_ended.is_empty()
            && allowed == ["working"]
            && second == ["awaiting_permission"]
            && ended == ["working", "idle"],
        json!({
            "first": first, "anotherEnded": another_ended, "allowed": allowed,
            "second": second, "ended": ended,
        }),
    );

    j.step("embedded codex: switching reviewer to user raises awaiting_permission on the hook");
    type_line(&c, &term, "reviewer-user").await;
    let seen = changes_until(&mut rx, &term, |c| {
        c.state == PtyAgentState::AwaitingPermission
    })
    .await;
    let user_states = states(&seen);
    type_line(&c, &term, "esc").await;
    changes_until(&mut rx, &term, |c| c.state == PtyAgentState::Idle).await;
    type_line(&c, &term, "person-ask").await;
    let asks = states(&changes_until(&mut rx, &term, asking).await);
    type_line(&c, &term, "allow-as-another-asks").await;
    let another_asks = states(&changes_within(&mut rx, &term, quiet).await);
    type_line(&c, &term, "allow-as-another-starts").await;
    let another_starts = states(&changes_until(&mut rx, &term, working).await);
    type_line(&c, &term, "esc").await;
    changes_until(&mut rx, &term, |c| c.state == PtyAgentState::Idle).await;
    j.guard(
        "an answer clears the ask though another call reported before the redraw, unless that call asks too",
        asks == ["working", "awaiting_permission"]
            && another_asks == ["awaiting_permission"]
            && another_starts == ["working"],
        json!({ "asks": asks, "anotherAsks": another_asks, "anotherStarts": another_starts }),
    );
    type_line(&c, &term, "exit").await;
    changes_until(&mut rx, &term, |c| c.state == PtyAgentState::Exited).await;
    wait_for_exit(&mut codex_events, IO).await;
    j.guard(
        "user reviewer transitions immediately to awaiting_permission",
        user_states == ["working", "awaiting_permission"],
        json!({ "states": user_states }),
    );

    j.step("embedded codex: unknown reviewer fails safe as waiting for the person");
    let (launched, mut fresh_events) = launch_pty(&c, &ws, "codex").await;
    let fresh = launched.terminal_id.clone();
    j.alias(&fresh, "$FRESH_CODEX");
    changes_until(&mut rx, &fresh, |c| c.state == PtyAgentState::Idle).await;
    type_line(&c, &fresh, "ask").await;
    let seen = changes_until(&mut rx, &fresh, |c| {
        c.state == PtyAgentState::AwaitingPermission
    })
    .await;
    let unknown_states = states(&seen);
    type_line(&c, &fresh, "exit").await;
    changes_until(&mut rx, &fresh, |c| c.state == PtyAgentState::Exited).await;
    wait_for_exit(&mut fresh_events, IO).await;
    j.guard(
        "without a known reviewer, PermissionRequest enters awaiting_permission immediately",
        unknown_states == ["awaiting_permission"],
        json!({ "states": unknown_states }),
    );

    j.step("shutdown");
    let stopped = server.shutdown(&c).await;
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code(), "listening": stopped.still_listening }),
    );
    j.finish();
}

// windows: CodexRemote uses a unix:// app-server socket, so Codex PTY runs embedded on Windows
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_remote_auto_review_asks() {
    // WHY: only macOS sets a variable on it, below.
    #[cfg_attr(not(target_os = "macos"), expect(unused_mut))]
    let mut sandbox = Sandbox::new();
    #[cfg(target_os = "macos")]
    let _short_tmp = {
        let dir = tempfile::Builder::new()
            .prefix("hl-")
            .tempdir_in("/tmp")
            .expect("short tmpdir");
        sandbox.set_env("TMPDIR", dir.path());
        dir
    };
    let remote_codex = install(&sandbox, "codex-remote", PTY_CODEX_REMOTE);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("codex_remote_auto_review_asks", &sandbox);
    let staged = stage_server_in(&sandbox, "App Support (dev)");
    let server = Server::start_from(&staged, &sandbox).await;
    let c = server.client();
    let mut rx = c.take_events().expect("runtime events");
    j.call(
        &c,
        Request::AnnounceClient {
            client_id: "desktop-a".into(),
            device: "device-a".into(),
            capabilities: TARGETED_EVENTS.iter().map(|k| k.to_string()).collect(),
        },
    )
    .await
    .expect("announce_client");
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "Codex remote auto review").await;
    let ws = text(&view, "/item/id");
    set_engine(&mut j, &c, "codex", &remote_codex, &[]).await;

    j.step("remote codex: unconfigured 0.180.0 default switches to user reviewer without TUI -c");
    let (default_launched, mut default_events) = launch_pty(&c, &ws, "codex").await;
    let dterm = default_launched.terminal_id.clone();
    j.alias(&dterm, "$REMOTE_DEFAULT_CODEX");
    changes_until(&mut rx, &dterm, |c| c.state == PtyAgentState::Idle).await;
    let default_ready = eventually(IO, || {
        let log = launch_log(&sandbox, &dterm).join("remote.ready");
        log.exists()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    type_line(&c, &dterm, "reviewer-ask").await;
    let default_seen = changes_until(&mut rx, &dterm, |c| {
        c.state == PtyAgentState::AwaitingPermission || c.state == PtyAgentState::Idle
    })
    .await;
    let default_states = states(&default_seen);
    let default_asked = default_seen
        .last()
        .is_some_and(|c| c.state == PtyAgentState::AwaitingPermission);
    if default_asked {
        type_line(&c, &dterm, "resolve-reviewer-ask").await;
        changes_until(&mut rx, &dterm, |c| c.state == PtyAgentState::Idle).await;
    }
    let default_argv =
        std::fs::read_to_string(launch_log(&sandbox, &dterm).join("argv.log")).unwrap_or_default();
    let no_tui_reviewer_flag = !default_argv.contains("approvals_reviewer");
    type_line(&c, &dterm, "exit").await;
    changes_until(&mut rx, &dterm, |c| c.state == PtyAgentState::Exited).await;
    wait_for_exit(&mut default_events, IO).await;
    j.guard(
        "remote codex switches unconfigured 0.180.0 default to user reviewer without passing approvals_reviewer to TUI",
        default_ready && default_asked && no_tui_reviewer_flag,
        json!({
            "ready": default_ready,
            "states": default_states,
            "noTuiReviewerFlag": no_tui_reviewer_flag,
        }),
    );

    let codex_config = sandbox.home.join(".codex").join("config.toml");
    std::fs::create_dir_all(codex_config.parent().expect("codex home")).expect("codex home");
    std::fs::write(&codex_config, "approvals_reviewer = \"auto_review\"\n")
        .expect("write user codex config");

    j.step("remote codex: auto_review ask settled by codex never asks");
    let (launched, mut remote_events) = launch_pty(&c, &ws, "codex").await;
    let rterm = launched.terminal_id.clone();
    j.alias(&rterm, "$REMOTE_CODEX");
    changes_until(&mut rx, &rterm, |c| c.state == PtyAgentState::Idle).await;
    let deadline = tokio::time::Instant::now() + IO;
    let mut is_remote = false;
    while tokio::time::Instant::now() < deadline {
        let ready = c
            .list_pty_agents(Some(ws.clone()))
            .await
            .expect("list_pty_agents")
            .into_iter()
            .find(|a| a.terminal_id == rterm)
            .is_some_and(|a| {
                a.status.controllable && a.status.model.as_deref() == Some("gpt-5.6-luna")
            });
        if ready {
            is_remote = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    type_line(&c, &rterm, "auto-settle").await;
    let seen = changes_in(&first_turn(&mut rx, &rterm).await, &rterm);
    let remote_auto = states(&seen);
    let remote_auto_reply = seen.last().and_then(|c| c.last_reply.clone());
    j.guard(
        "remote codex under auto_review never enters awaiting_permission when codex settles the ask",
        is_remote
            && remote_auto == ["working", "idle"]
            && remote_auto_reply.as_deref() == Some("done: remote-auto"),
        json!({ "controllable": is_remote, "states": remote_auto, "lastReply": remote_auto_reply }),
    );

    j.step("remote codex: late handover via requestApproval raises awaiting_permission");
    type_line(&c, &rterm, "late-handover-review").await;
    let during_review = changes_within(&mut rx, &rterm, Duration::from_millis(600)).await;
    let review_states = states(&during_review);
    type_line(&c, &rterm, "late-handover-request").await;
    let seen = changes_until(&mut rx, &rterm, |c| {
        c.state == PtyAgentState::AwaitingPermission
    })
    .await;
    let handover_states = states(&seen);
    type_line(&c, &rterm, "resolve").await;
    let resolved = changes_until(&mut rx, &rterm, |c| c.state == PtyAgentState::Idle).await;
    let resolved_states = states(&resolved);
    j.guard(
        "remote codex stays working until requestApproval arrives, then enters awaiting_permission and clears on serverRequest/resolved",
        review_states == ["working"]
            && handover_states == ["awaiting_permission"]
            && resolved_states == ["working", "idle"],
        json!({ "review": review_states, "handover": handover_states, "resolved": resolved_states }),
    );

    j.step("remote codex: sub-agent ask raises awaiting_permission and clears on resolve");
    type_line(&c, &rterm, "kid-ask").await;
    let seen = changes_until(&mut rx, &rterm, |c| {
        c.state == PtyAgentState::AwaitingPermission
    })
    .await;
    let kid_states = states(&seen);
    type_line(&c, &rterm, "resolve-kid").await;
    let resolved = changes_until(&mut rx, &rterm, |c| c.state == PtyAgentState::Idle).await;
    let kid_resolved = states(&resolved);
    let kid_reply = resolved.last().and_then(|c| c.last_reply.clone());
    j.guard(
        "sub-agent requestApproval under auto_review raises awaiting_permission and clears on serverRequest/resolved",
        kid_states == ["working", "awaiting_permission"]
            && kid_resolved == ["working", "idle"]
            && kid_reply.as_deref() == Some("done: kid-ask"),
        json!({ "asked": kid_states, "resolved": kid_resolved, "lastReply": kid_reply }),
    );

    j.step("remote codex: thread/settings/updated toggles user and guardian_subagent");
    type_line(&c, &rterm, "switch-user").await;
    let seen = changes_until(&mut rx, &rterm, |c| {
        c.state == PtyAgentState::AwaitingPermission
    })
    .await;
    let user_states = states(&seen);
    tokio::time::sleep(Duration::from_millis(200)).await;
    type_line(&c, &rterm, "resolve-user-running").await;
    let allowed_while_running =
        states(&changes_within(&mut rx, &rterm, Duration::from_secs(2)).await);
    type_line(&c, &rterm, "finish-user").await;
    changes_until(&mut rx, &rterm, |c| c.state == PtyAgentState::Idle).await;

    type_line(&c, &rterm, "user-decline-ask").await;
    changes_until(&mut rx, &rterm, |c| {
        c.state == PtyAgentState::AwaitingPermission
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    type_line(&c, &rterm, "resolve-user-decline").await;
    let declined_carrying_on =
        states(&changes_within(&mut rx, &rterm, Duration::from_secs(2)).await);
    type_line(&c, &rterm, "stop-user-decline").await;
    changes_until(&mut rx, &rterm, |c| c.state == PtyAgentState::Idle).await;

    type_line(&c, &rterm, "guardian-alias").await;
    let seen = changes_until(&mut rx, &rterm, |c| c.state == PtyAgentState::Idle).await;
    let alias_states = states(&seen);
    type_line(&c, &rterm, "exit").await;
    changes_until(&mut rx, &rterm, |c| c.state == PtyAgentState::Exited).await;
    wait_for_exit(&mut remote_events, IO).await;
    j.guard(
        "user clears to working immediately on allow and decline even with shell-wrapped request commands, and guardian_subagent stays working until idle",
        user_states == ["working", "awaiting_permission"]
            && allowed_while_running == ["working"]
            && declined_carrying_on == ["working"]
            && alias_states == ["working", "idle"],
        json!({
            "user": user_states,
            "allowedWhileRunning": allowed_while_running,
            "declinedCarryingOn": declined_carrying_on,
            "guardianAlias": alias_states,
        }),
    );

    j.step(
        "spawned remote codex: auto-settle never notifies or wakes the spawner, late handover does",
    );
    let pty_claude = install(&sandbox, "pty-claude-spawner", PTY_CLAUDE);
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    let (spawner, _sid, mut spawner_events) = c
        .pty_launch_stream(
            ws.clone(),
            "claude-code".into(),
            PtyLaunchSession {
                session_id: None,
                resume: false,
                bypass: true,
                model: None,
                permission_mode: None,
                effort: None,
                first_prompt: None,
                stage: None,
            },
            80,
            24,
        )
        .await
        .expect("pty_launch spawner");
    let spawner_term = spawner.terminal_id.clone();
    j.alias(&spawner_term, "$SPAWNER");
    changes_until(&mut rx, &spawner_term, |c| c.state == PtyAgentState::Idle).await;
    let spawner_env = agent_env(&sandbox, &spawner_term);
    let mut mcp = McpDriver::start(&spawner_env, false);
    mcp.initialize("2025-06-18").await;
    let spawned_raw = tool_text(
        &mcp.call(
            "spawn_agent",
            json!({
                "terminal_engine": "codex",
                "permission_mode": "default",
                "title": "Codex Child",
            }),
        )
        .await,
    );
    let spawned: Value = serde_json::from_str(&spawned_raw).unwrap_or(Value::Null);
    let child = text(&spawned, "/terminalId");
    j.alias(&child, "$CHILD_CODEX");
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let ready = c
            .list_pty_agents(Some(ws.clone()))
            .await
            .expect("list_pty_agents")
            .into_iter()
            .find(|a| a.terminal_id == child)
            .is_some_and(|a| {
                a.status.controllable
                    && a.status.model.as_deref() == Some("gpt-5.6-luna")
                    && a.state == PtyAgentState::Idle
            });
        if ready {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    while rx.try_recv().is_ok() {}
    type_line(&c, &child, "auto-settle").await;
    let auto_events = first_turn(&mut rx, &child).await;
    let auto_notified = auto_events.iter().any(|e| {
        matches!(
            e,
            RuntimeEvent::UiRequested {
                request: hyprlayer_core::models::UiRequest::Notify { terminal_id, .. }
            } if terminal_id.as_deref() == Some(child.as_str())
        )
    });
    let auto_states = states(&changes_in(&auto_events, &child));
    let spawner_stdin = launch_log(&sandbox, &spawner_term).join("stdin.log");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let auto_asked_spawner = lines(&spawner_stdin)
        .iter()
        .any(|l| l.contains("is asking") || l.contains("permission prompt"));

    type_line(&c, &child, "child-late-handover").await;
    let handover_events = events_until(&mut rx, IO, |e| {
        change_of(e, &child).is_some_and(|ch| ch.state == PtyAgentState::AwaitingPermission)
    })
    .await;
    let handover_notified = handover_events.iter().any(|e| {
        matches!(
            e,
            RuntimeEvent::UiRequested {
                request: hyprlayer_core::models::UiRequest::Notify { terminal_id, .. }
            } if terminal_id.as_deref() == Some(child.as_str())
        )
    });
    let spawner_heard_ask = eventually(IO, || {
        lines(&spawner_stdin)
            .iter()
            .any(|l| l.contains("answer_prompt (prompt_id"))
    })
    .await;
    let prompt_id = lines(&spawner_stdin).iter().rev().find_map(|l| {
        let after = l.split("answer_prompt (prompt_id ").nth(1)?;
        after.split(')').next().map(str::to_string)
    });
    if let Some(pid) = &prompt_id {
        let _ = mcp
            .call(
                "answer_prompt",
                json!({ "terminal_id": child, "prompt_id": pid, "option": 1 }),
            )
            .await;
    }
    let after_answer = changes_until(&mut rx, &child, |c| c.state == PtyAgentState::Idle).await;
    let after_reply = after_answer.last().and_then(|c| c.last_reply.clone());
    j.guard(
        "auto-settle sends neither UiRequest::Notify nor a spawner ask notice; late handover sends both and answer_prompt settles it",
        auto_states == ["working", "idle"]
            && !auto_notified
            && !auto_asked_spawner
            && handover_notified
            && spawner_heard_ask
            && prompt_id.is_some()
            && after_reply.as_deref() == Some("done: lead-answered"),
        json!({
            "autoStates": auto_states,
            "autoNotified": auto_notified,
            "autoAskedSpawner": auto_asked_spawner,
            "handoverNotified": handover_notified,
            "spawnerHeardAsk": spawner_heard_ask,
            "hasPromptId": prompt_id.is_some(),
            "afterReply": after_reply,
        }),
    );

    j.step(
        "spawned remote codex: overlapping main and sub-agent asks stay awaiting until both settle",
    );
    while rx.try_recv().is_ok() {}
    type_line(&c, &child, "overlap-asks").await;
    changes_until(&mut rx, &child, |c| {
        c.state == PtyAgentState::AwaitingPermission
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let first_raw = tool_text(
        &mcp.call("read_prompt", json!({ "terminal_id": child }))
            .await,
    );
    let first: Value = serde_json::from_str(&first_raw).unwrap_or(Value::Null);
    let first_id = text(&first, "/promptId");
    let first_is_root = first["text"]
        .as_str()
        .is_some_and(|t| t.contains("echo root"));
    if !first_id.is_empty() {
        let _ = mcp
            .call(
                "answer_prompt",
                json!({ "terminal_id": child, "prompt_id": first_id, "option": 1 }),
            )
            .await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    let still_asking_after_first = c
        .list_pty_agents(Some(ws.clone()))
        .await
        .expect("list_pty_agents")
        .into_iter()
        .find(|a| a.terminal_id == child)
        .is_some_and(|a| a.state == PtyAgentState::AwaitingPermission);
    let second_raw = tool_text(
        &mcp.call("read_prompt", json!({ "terminal_id": child }))
            .await,
    );
    let second: Value = serde_json::from_str(&second_raw).unwrap_or(Value::Null);
    let second_id = text(&second, "/promptId");
    let second_is_kid = second["text"]
        .as_str()
        .is_some_and(|t| t.contains("echo kid"));
    if !second_id.is_empty() {
        let _ = mcp
            .call(
                "answer_prompt",
                json!({ "terminal_id": child, "prompt_id": second_id, "option": 1 }),
            )
            .await;
    }
    let overlap_done = changes_until(&mut rx, &child, |c| c.state == PtyAgentState::Idle).await;
    let overlap_reply = overlap_done.last().and_then(|c| c.last_reply.clone());
    drop(mcp);
    type_line(&c, &child, "exit").await;
    type_line(&c, &spawner_term, "exit").await;
    wait_for_exit(&mut spawner_events, IO).await;
    j.guard(
        "answering the main ask keeps awaiting_permission for the sub-agent ask, read_prompt then shows the sub-agent ask, and answering it finishes the turn",
        first_is_root
            && still_asking_after_first
            && second_is_kid
            && !first_id.is_empty()
            && !second_id.is_empty()
            && first_id != second_id
            && overlap_reply.as_deref() == Some("done: overlap"),
        json!({
            "firstIsRoot": first_is_root,
            "stillAskingAfterFirst": still_asking_after_first,
            "secondIsKid": second_is_kid,
            "distinctPrompts": !first_id.is_empty() && !second_id.is_empty() && first_id != second_id,
            "overlapReply": overlap_reply,
        }),
    );

    j.step("shutdown");
    let stopped = server.shutdown(&c).await;
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code(), "listening": stopped.still_listening }),
    );
    j.finish();
}
