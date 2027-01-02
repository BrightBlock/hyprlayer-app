//! With app actions in a CLI, an agent's spawn_agent and approve_plan start a PTY agent in the
//! default engine: the stage's prompt is composed and delivered with the caller's header after it,
//! and the stage's deny list still applies. A pinned harness, a stage on an engine without its
//! guardrails, an unhooked TUI for a non-bypass caller, or the setting off keeps a session.
//!
//! The lead is `goal_stub`'s claude stand-in and the engine `agent_stub`'s PTY claude.
#![cfg(unix)] // windows: links archived-contexts with `std::os::unix::fs::symlink` and probes the volume with Unix `MetadataExt` and `hdiutil`

use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_core::models::{
    AgentControlLevel, PermissionMode, PtyAgentState, PtyLaunchSession, WorktreeMode,
};
use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{
    McpDriver, PTY_CLAUDE, agent_env, delivered, env_var, install, launch_log, launch_pty, lines,
    set_engine, set_level, tool_failed, tool_text, type_line, update_settings,
};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, keystrokes, text};
use hyprlayer_proto::PROTOCOL_VERSION;
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;
use hyprlayer_server::transport::{Control, FrameReader, FrameWriter};
use tokio::net::UnixStream;

const IO: Duration = Duration::from_secs(30);
const PLAN: &str = "---\ntitle: Spawned plan\ntype: plan\nstatus: draft\nauthor: e2e\n---\n\n# Spawned plan\n\n## Phase 1\n";

fn parse_quitter_report(report: Option<&str>, quitter: &str) -> (bool, Option<String>, bool) {
    let body = report.and_then(|t| t.split_once("\n\n")).map(|(_, b)| b);
    let head = body
        .and_then(|b| b.lines().next())
        .map(|line| line.replace(quitter, "$QUITTER"));
    let trust_tail = body.is_some_and(|b| {
        b.contains("Quick safety check: Is this a project you created or one you trust?")
    });
    let ok = report.is_some_and(|t| {
        t.starts_with("[from hyprlayer · wake ")
            && t.contains(&format!(
                "terminal {quitter}: the agent exited (code 0) before the message could be sent"
            ))
            && trust_tail
    });
    (ok, head, trust_tail)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_spawn_in_cli() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let pty_claude = install(&sandbox, "pty-claude", PTY_CLAUDE);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("agent_spawn_in_cli", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "Spawns").await;
    let ws = text(&view, "/item/id");
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;
    update_settings(&mut j, &c, |s| {
        s.multiplexer.enabled = true;
        s.agent_control.max_live_children = 10;
        s.providers.claude.default_model = Some("haiku".into());
    })
    .await;
    let lead = start_lead(&mut j, &c, &ws).await;
    let mut mcp = driver(&mut j, &sandbox, &lead).await;
    let header = format!("[from agent \"Lead\" · {lead}]");

    j.step("spawn_agent opens the default engine");
    let spawned = parsed(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_REVIEW", "title": "Reviewer" }),
        )
        .await,
    );
    let terminal = spawned["terminalId"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    j.alias(&terminal, "$REVIEWER");
    let log = launch_log(&sandbox, &terminal);
    let note = format!(
        "Your spawner is Lead (session {lead}). Your final reply is your report. To message it \
         mid-task, use mcp__hyprlayer__message_agent with session_id {lead}, not SendMessage. \
         hyprlayer refuses the message if that session runs in a higher permission mode than \
         yours."
    );
    let expected = delivered(&format!("E2E_REVIEW\n\n{header}\n\n{note}"));
    let stdin = log.join("stdin.log");
    let typed = eventually(IO, || lines(&stdin) == expected).await;
    j.guard(
        "a PTY agent, not a session, typed the prompt with the caller's header and spawner note after it",
        !terminal.is_empty() && spawned.get("sessionId").is_none() && typed,
        json!({ "engineId": spawned["engineId"], "hasSessionId": spawned.get("sessionId").is_some(), "matchesThePaste": typed }),
    );
    let argv = lines(&log.join("argv"));
    let model = flag_value(&argv, "--model");
    j.guard(
        "a spawn that names no model launches the configured default claude model",
        model.as_deref() == Some("haiku"),
        json!({ "model": model }),
    );

    answers_prompts(&mut j, &c, &sandbox, &mut mcp, &ws, &lead, &terminal).await;

    j.step("archiving a workstream ends the PTY agent spawned into it, and only that one");
    let shelf = create_workstream(&mut j, &c, &project, "Shelved").await;
    let shelf_slug = text(&shelf, "/item/slug");
    let shelf_tree = PathBuf::from(text(&shelf, "/item/worktreePath"));
    let shelf = text(&shelf, "/item/id");
    let shelved = parsed(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_SHELVED", "title": "Shelved", "workstream_id": shelf }),
        )
        .await,
    );
    let shelved = shelved["terminalId"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    j.alias(&shelved, "$SHELVED");
    let pid_file = launch_log(&sandbox, &shelved).join("pid");
    let started = eventually(IO, || pid_file.is_file()).await;
    let pid = std::fs::read_to_string(&pid_file).unwrap_or_default();
    let shelved_session = c
        .list_pty_agents(Some(shelf.clone()))
        .await
        .expect("list_pty_agents")
        .into_iter()
        .find_map(|a| a.provider_session_id)
        .unwrap_or_default();
    j.alias(&shelved_session, "$SHELVED_SESSION");

    let other = OtherFilesystem::mount(&sandbox);
    j.alias(other.root.display().to_string(), "$OTHER_FS");
    let archive_root = repo.join("archived-contexts");
    std::os::unix::fs::symlink(&other.root, &archive_root).expect("link archived-contexts");
    let archived_tree = archive_root.join(&shelf_slug);
    std::fs::create_dir_all(&archived_tree).expect("block the archive destination");
    let refused = j
        .call(
            &c,
            Request::ArchiveWorkstream {
                id: shelf.clone(),
                skip_scripts: true,
            },
        )
        .await
        .err()
        .map(|e| e.code);
    let status = workstream_status(&mut j, &c, &project, &shelf).await;
    let still_running = alive(pid.trim())
        && c.list_pty_agents(Some(shelf.clone()))
            .await
            .is_ok_and(|a| a.iter().any(|a| a.terminal_id == shelved));
    j.guard(
        "an archive that cannot move the worktree fails before stopping anything: the workstream stays active, its agent running, its worktree in place",
        refused.is_some() && status == "active" && still_running && shelf_tree.join(".git").exists(),
        json!({ "refused": refused.is_some(), "status": status, "agentRunning": still_running, "worktreeInPlace": shelf_tree.join(".git").exists() }),
    );

    std::fs::remove_dir(&archived_tree).expect("clear the archive destination");
    j.call(
        &c,
        Request::ArchiveWorkstream {
            id: shelf.clone(),
            skip_scripts: true,
        },
    )
    .await
    .expect("archive_workstream");
    let status = workstream_status(&mut j, &c, &project, &shelf).await;
    let listed_at = git_worktrees(&repo);
    let tracked = listed_at.iter().any(|p| same_dir(p, &archived_tree));
    j.note("archive_filesystem", json!(other.kind));
    j.guard(
        "archiving onto another filesystem copies the worktree, repoints git at the copy and removes the original",
        status == "archived"
            && other.distinct
            && archived_tree.join(".git").is_file()
            && !shelf_tree.exists()
            && tracked,
        json!({ "status": status, "otherFilesystem": other.distinct, "archived": archived_tree.join(".git").is_file(), "originalGone": !shelf_tree.exists(), "gitTracksTheCopy": tracked }),
    );
    let exited = eventually(IO, || !alive(pid.trim())).await;
    let listed: Vec<String> = c
        .list_pty_agents(None)
        .await
        .expect("list_pty_agents")
        .into_iter()
        .map(|a| a.terminal_id)
        .collect();
    let lead_live = c
        .list_active_sessions()
        .await
        .expect("list_active_sessions")
        .iter()
        .any(|a| a.session.id == lead);
    j.guard(
        "the shelved agent's process exits and leaves the list; the lead and its reviewer in another workstream stay up",
        started
            && exited
            && !listed.contains(&shelved)
            && listed.contains(&terminal)
            && lead_live,
        json!({ "started": started, "exited": exited, "shelvedListed": listed.contains(&shelved), "reviewerListed": listed.contains(&terminal), "leadLive": lead_live }),
    );
    j.step("a spawn into a worktree hyprlayer made gets past claude's folder-trust prompt");
    set_engine(
        &mut j,
        &c,
        "claude-code",
        &pty_claude,
        &["--stub-trust", "--stub-trust-again"],
    )
    .await;
    let trusted = terminal_of(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_OWNED", "title": "Owned" }),
        )
        .await,
    );
    j.alias(&trusted, "$OWNED");
    let asked = wake_id(
        &mcp.call(
            "wake_when",
            json!({ "condition": { "kind": "terminal", "terminalId": trusted, "until": "needs_you" } }),
        )
        .await,
    );
    let stdin = launch_log(&sandbox, &trusted).join("stdin.log");
    let mut expected = vec!["trust".to_string(), "trust".to_string()];
    expected.extend(delivered(&format!("E2E_OWNED\n\n{header}\n\n{note}")));
    let typed = eventually(IO, || lines(&stdin) == expected).await;
    let pending = mcp.call("wake_when", json!({})).await;
    let never_asked = tool_text(&pending).contains(&asked);
    mcp.call("wake_when", json!({ "cancel": asked })).await;
    j.guard(
        "hyprlayer answers yes for its own worktree, again when the prompt comes back, without ever showing the agent as needing you, then the prompt arrives",
        typed && never_asked,
        json!({ "typed": lines(&stdin).first(), "neverAsked": never_asked }),
    );
    mcp.call("kill_agent", json!({ "terminal_id": trusted }))
        .await;
    assert!(
        reaches(&c, &ws, &trusted, None).await,
        "the owned agent outlived kill_agent"
    );

    j.step(
        "a spawn into a folder hyprlayer didn't make waits on the person, then sends its prompt",
    );
    set_engine(&mut j, &c, "claude-code", &pty_claude, &["--stub-trust"]).await;
    let main = j
        .call(
            &c,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "Main".into(),
                base: None,
                mode: WorktreeMode::Inplace,
                branch: Some("main".into()),
                branch_prefix: None,
            },
        )
        .await
        .expect("create the in-place workstream");
    let main = text(&main, "/item/id");
    let truster = terminal_of(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_TRUSTED", "title": "Truster", "workstream_id": main }),
        )
        .await,
    );
    j.alias(&truster, "$TRUSTER");
    let wake = wake_id(
        &mcp.call(
            "wake_when",
            json!({ "condition": { "kind": "terminal", "terminalId": truster, "until": "needs_you" } }),
        )
        .await,
    );
    let woke = lead_turn(&c, &lead, &format!("wake {wake}]")).await;
    let state = pty_state(&c, &main, &truster).await;
    let stdin = launch_log(&sandbox, &truster).join("stdin.log");
    let untouched = lines(&stdin).is_empty();
    keys(&c, &truster, "\x1b[B\r").await;
    let mut expected = vec!["trust".to_string()];
    expected.extend(delivered(&format!("E2E_TRUSTED\n\n{header}\n\n{note}")));
    let typed = eventually(IO, || lines(&stdin) == expected).await;
    j.guard(
        "at the trust prompt the agent awaits permission and the spawner's needs_you wake fires; nothing is typed until the person trusts the folder, then the prompt arrives",
        woke.as_deref()
            .is_some_and(|t| t.ends_with(&format!("terminal {truster} \"Truster\" needs you")))
            && state == Some(PtyAgentState::AwaitingPermission)
            && untouched
            && typed,
        json!({
            "wakeFired": woke.is_some(),
            "wakeSaysNeedsYou": woke.as_deref().is_some_and(|t| t.ends_with("needs you")),
            "state": state,
            "nothingTypedWhileAsked": untouched,
            "promptAfterTrust": typed,
        }),
    );

    mcp.call("kill_agent", json!({ "terminal_id": truster }))
        .await;
    assert!(
        reaches(&c, &main, &truster, None).await,
        "the truster outlived kill_agent"
    );

    j.step("an agent that exits at the trust prompt is reported to its spawner");
    let quitter = terminal_of(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_QUIT", "title": "Quitter", "workstream_id": main }),
        )
        .await,
    );
    j.alias(&quitter, "$QUITTER");
    let asked = reaches(&c, &main, &quitter, Some(PtyAgentState::AwaitingPermission)).await;
    keys(&c, &quitter, "\r").await;
    let report = lead_turn(&c, &lead, &format!("terminal {quitter}: the agent exited")).await;
    let stdin = lines(&launch_log(&sandbox, &quitter).join("stdin.log"));
    let (report_ok, reported, has_trust_tail) = parse_quitter_report(report.as_deref(), &quitter);
    j.guard(
        "the spawner reads a hyprlayer turn saying its prompt was never delivered, and the prompt was never typed",
        asked && report_ok && stdin == ["no"],
        json!({
            "asked": asked,
            "reported": reported,
            "hasTrustTail": has_trust_tail,
            "typed": stdin,
        }),
    );
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;

    j.step("an unhooked engine falls back to a session for a non-bypass caller");
    set_engine(
        &mut j,
        &c,
        "claude-code",
        &pty_claude,
        &["--settings", "{}"],
    )
    .await;
    let fallback = parsed(
        &mcp.call("spawn_agent", json!({ "prompt": "E2E_FALLBACK" }))
            .await,
    );
    let ptys = c.list_pty_agents(Some(ws)).await.expect("list_pty_agents");
    // Only the reviewer's: the unhooked one was closed before the spawn returned.
    let closed = ptys.len() == 1;
    j.guard(
        "a claude that came up unhooked is closed, and the spawn becomes a session instead of a refusal",
        fallback["sessionId"].is_string() && fallback.get("terminalId").is_none() && closed,
        json!({ "result": fallback.get("sessionId").map(|_| "session"), "error": fallback.get("error"), "livePtys": ptys.len() }),
    );
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;

    j.step("approve_plan builds the plan in the default engine");
    set_mode(&mut j, &c, &lead, PermissionMode::BypassPermissions).await;
    let plan = write_plan(&mut j, &c, &project).await;
    c.agent_resize(terminal.clone(), 150, 45)
        .await
        .expect("agent_resize");
    let approved = parsed(&mcp.call("approve_plan", json!({ "plan": plan })).await);
    let implement = approved["terminalId"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    j.alias(&implement, "$IMPLEMENT");
    let log = launch_log(&sandbox, &implement);
    let stdin = log.join("stdin.log");
    let opened = eventually(IO, || {
        lines(&stdin)
            .first()
            .is_some_and(|line| line.starts_with("/implement_plan \x1b[200~"))
    })
    .await;
    let argv = lines(&log.join("argv"));
    let denies_push = argv
        .windows(2)
        .any(|w| w[0] == "--disallowedTools" && w[1] == "Bash(git push:*)");
    let bypasses = argv.iter().any(|a| a == "--dangerously-skip-permissions");
    let active = eventually(IO, || plan_status(&plan) == "active").await;
    j.guard(
        "/implement_plan is typed with the rest pasted as its arguments, under Implement's deny list, in the bypass caller's mode, and the plan turns active",
        opened && denies_push && bypasses && active,
        json!({ "opensWithTheSkill": opened, "deniesPush": denies_push, "bypasses": bypasses, "planActive": active }),
    );

    j.step("a spawn after a desktop fitted an agent tab starts at that tab's size");
    let first = lines(&launch_log(&sandbox, &terminal).join("size"));
    let fitted = lines(&log.join("size"));
    j.guard(
        "the reviewer, spawned before any fit, starts at 120x32; the implementer, spawned after a 150x45 tab fit, starts at 150x45",
        first == ["32 120"] && fitted == ["45 150"],
        json!({ "reviewer": first, "implementer": fitted }),
    );

    j.step("a desktop fits an agent tab and disconnects, and the next spawn starts at the default size");
    fit_and_disconnect(server.socket(), &terminal, 200, 60).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let late = terminal_of(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_REVIEW", "title": "Late reviewer" }),
        )
        .await,
    );
    j.alias(&late, "$LATE");
    let size_file = launch_log(&sandbox, &late).join("size");
    let started = eventually(IO, || size_file.is_file()).await;
    let late_size = lines(&size_file);
    j.guard(
        "a size from a desktop that left is not used: the spawn starts at 120x32",
        started && late_size == ["32 120"],
        json!({ "size": late_size }),
    );
    let _ = c.terminal_close(late).await;

    j.step("a stage on an engine that can't apply its guardrails keeps a session");
    update_settings(&mut j, &c, |s| {
        s.multiplexer.default_engine_id = "codex".into()
    })
    .await;
    let codex = parsed(&mcp.call("validate_plan", json!({ "plan": plan })).await);
    j.guard(
        "validate_plan with codex as the default engine starts a validate session, whose posture is read-only",
        codex["sessionId"].is_string() && codex["stage"] == json!("validate"),
        json!({ "hasSessionId": codex["sessionId"].is_string(), "stage": codex["stage"], "error": codex.get("error") }),
    );
    update_settings(&mut j, &c, |s| {
        s.multiplexer.default_engine_id = "claude-code".into()
    })
    .await;

    j.step("a named harness follows the app-actions setting");
    update_settings(&mut j, &c, |s| {
        s.multiplexer.default_engine_id = "codex".into()
    })
    .await;
    let named_cli = parsed(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_PINNED", "harness": "claude", "model": "sonnet" }),
        )
        .await,
    );
    let named_id = named_cli["terminalId"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    j.alias(&named_id, "$NAMED_CLI");
    let named_argv = launch_log(&sandbox, &named_id).join("argv");
    let _ = eventually(IO, || named_argv.is_file()).await;
    let named_model = flag_value(&lines(&named_argv), "--model");
    j.guard(
        "with actions in a CLI, naming harness opens that provider's PTY engine with its model",
        named_cli["engineId"] == "claude-code"
            && named_cli.get("sessionId").is_none()
            && named_model.as_deref() == Some("sonnet"),
        json!({ "engineId": named_cli["engineId"], "hasSessionId": named_cli.get("sessionId").is_some(), "model": named_model }),
    );
    let _ = c.terminal_close(named_id).await;
    update_settings(&mut j, &c, |s| {
        for engine in &mut s.multiplexer.engines {
            if engine.id == "claude-code" {
                engine.enabled = false;
            }
        }
    })
    .await;
    let disabled_cli = parsed(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_DISABLED_ENGINE", "harness": "claude", "model": "sonnet" }),
        )
        .await,
    );
    let disabled_model = session_model(&sandbox, &disabled_cli).await;
    j.guard(
        "when that provider's terminal engine is disabled, naming harness opens a composer session in that provider",
        disabled_cli["sessionId"].is_string()
            && disabled_cli.get("terminalId").is_none()
            && disabled_model.as_deref() == Some("sonnet"),
        json!({ "hasSessionId": disabled_cli["sessionId"].is_string(), "hasTerminalId": disabled_cli.get("terminalId").is_some(), "model": disabled_model }),
    );
    update_settings(&mut j, &c, |s| {
        for engine in &mut s.multiplexer.engines {
            if engine.id == "claude-code" {
                engine.enabled = true;
            }
        }
        s.multiplexer.default_engine_id = "claude-code".into();
    })
    .await;

    j.step("with app actions in a chat, spawns stay sessions unless terminal_engine is named");
    update_settings(&mut j, &c, |s| s.multiplexer.actions_in_cli = false).await;
    let chat = parsed(
        &mcp.call("spawn_agent", json!({ "prompt": "E2E_CHAT" }))
            .await,
    );
    j.guard(
        "spawn_agent starts a composer session",
        chat["sessionId"].is_string() && chat.get("terminalId").is_none(),
        json!({ "hasSessionId": chat["sessionId"].is_string(), "hasTerminalId": chat.get("terminalId").is_some() }),
    );
    let model = session_model(&sandbox, &chat).await;
    j.guard(
        "a session spawn that names no model launches the configured default",
        model.as_deref() == Some("haiku"),
        json!({ "model": model }),
    );
    let named_chat = parsed(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_NAMED_CHAT", "harness": "claude", "model": "sonnet" }),
        )
        .await,
    );
    let named_chat_model = session_model(&sandbox, &named_chat).await;
    j.guard(
        "naming harness with actions in a chat opens a composer session with that model",
        named_chat["sessionId"].is_string()
            && named_chat.get("terminalId").is_none()
            && named_chat_model.as_deref() == Some("sonnet"),
        json!({ "hasSessionId": named_chat["sessionId"].is_string(), "hasTerminalId": named_chat.get("terminalId").is_some(), "model": named_chat_model }),
    );
    let forced_pty = parsed(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_FORCED_PTY", "terminal_engine": "claude-code" }),
        )
        .await,
    );
    let forced_id = forced_pty["terminalId"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    j.alias(&forced_id, "$FORCED_PTY");
    j.guard(
        "terminal_engine still forces a PTY agent when actions are in a chat",
        forced_pty["engineId"] == "claude-code" && forced_pty.get("sessionId").is_none(),
        json!({ "engineId": forced_pty["engineId"], "hasSessionId": forced_pty.get("sessionId").is_some() }),
    );
    let _ = c.terminal_close(forced_id).await;

    j.step("an archived workstream's agents never start again, across a server restart");
    let relaunch = c
        .pty_launch_stream(
            shelf.clone(),
            "claude-code".into(),
            PtyLaunchSession {
                session_id: Some(shelved_session.clone()),
                resume: true,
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
        .err()
        .map(|e| e.code);
    j.guard(
        "a desktop tab's resume of the archived agent is refused",
        relaunch.as_deref() == Some("workstream_archived"),
        json!({ "refusal": relaunch }),
    );
    let launched_before = launch_count(&sandbox);
    drop(mcp);
    let stopped = server.shutdown(&c).await;
    let server = Server::start(&sandbox).await;
    let c = server.client();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let ptys = c
        .list_pty_agents(Some(shelf.clone()))
        .await
        .expect("list_pty_agents");
    let sessions = c
        .list_active_sessions()
        .await
        .expect("list_active_sessions")
        .iter()
        .filter(|a| a.session.workstream_id == shelf)
        .count();
    let relaunch = c
        .pty_launch_stream(
            shelf.clone(),
            "claude-code".into(),
            PtyLaunchSession {
                session_id: Some(shelved_session),
                resume: true,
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
        .err()
        .map(|e| e.code);
    let launched = launch_count(&sandbox) - launched_before;
    j.guard(
        "after the restart nothing runs in the archived workstream and a resume is still refused",
        stopped.status.success()
            && ptys.is_empty()
            && sessions == 0
            && relaunch.as_deref() == Some("workstream_archived")
            && launched == 0,
        json!({ "cleanStop": stopped.status.success(), "ptyAgents": ptys.len(), "liveSessions": sessions, "refusal": relaunch, "newLaunches": launched }),
    );

    j.step("restoring from the other filesystem moves the worktree back");
    let restored = j
        .call(
            &c,
            Request::RestoreWorkstream {
                id: shelf,
                target: None,
            },
        )
        .await
        .map(|v| v["item"]["status"].clone());
    let tracked = git_worktrees(&repo)
        .iter()
        .any(|p| same_dir(p, &shelf_tree));
    j.guard(
        "the workstream is active again, its worktree back in place and known to git, and the copy gone",
        restored.as_ref().is_ok_and(|s| s == "active")
            && shelf_tree.join(".git").is_file()
            && !archived_tree.exists()
            && tracked,
        json!({ "status": restored.ok(), "back": shelf_tree.join(".git").is_file(), "copyGone": !archived_tree.exists(), "gitTracksIt": tracked }),
    );

    j.finish();
}

async fn workstream_status(j: &mut Journey, c: &RpcClient, project: &str, id: &str) -> String {
    let all = j
        .call(
            c,
            Request::ListWorkstreams {
                project_path: project.to_string(),
                include_archived: true,
            },
        )
        .await
        .expect("list_workstreams");
    all.as_array()
        .and_then(|rows| rows.iter().find(|r| text(r, "/item/id") == id))
        .map(|r| text(r, "/item/status"))
        .unwrap_or_default()
}

fn launch_count(sandbox: &Sandbox) -> usize {
    std::fs::read_dir(launch_log(sandbox, ""))
        .map(|d| d.count())
        .unwrap_or_default()
}

fn git_worktrees(repo: &Path) -> Vec<PathBuf> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .expect("git worktree list");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .map(PathBuf::from)
        .collect()
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// A directory on a filesystem other than the sandbox's: tmpfs on Linux, a disk image on macOS.
struct OtherFilesystem {
    root: PathBuf,
    kind: &'static str,
    distinct: bool,
    image: Option<PathBuf>,
}

impl OtherFilesystem {
    fn mount(sandbox: &Sandbox) -> Self {
        use std::os::unix::fs::MetadataExt;
        let (root, kind, image) = if cfg!(target_os = "macos") {
            let image = sandbox.root.join("other-fs.dmg");
            let root = sandbox.root.join("other-fs");
            let ok = |cmd: &mut std::process::Command| cmd.status().is_ok_and(|s| s.success());
            assert!(
                ok(std::process::Command::new("hdiutil")
                    .args([
                        "create", "-quiet", "-size", "64m", "-fs", "HFS+", "-volname", "hl-e2e"
                    ])
                    .arg(&image))
                    && ok(std::process::Command::new("hdiutil")
                        .args(["attach", "-quiet", "-nobrowse", "-mountpoint"])
                        .arg(&root)
                        .arg(&image)),
                "mount a disk image for a second filesystem"
            );
            (root, "a macOS disk image", Some(image))
        } else {
            let root = PathBuf::from(format!("/dev/shm/hl-e2e-{}", std::process::id()));
            std::fs::create_dir_all(&root).expect("a directory on tmpfs");
            (root, "tmpfs", None)
        };
        let dev = |p: &Path| std::fs::metadata(p).map(|m| m.dev()).ok();
        let distinct = dev(&root).is_some() && dev(&root) != dev(&sandbox.root);
        Self {
            root,
            kind,
            distinct,
            image,
        }
    }
}

impl Drop for OtherFilesystem {
    fn drop(&mut self) {
        if self.image.is_some() {
            let _ = std::process::Command::new("hdiutil")
                .args(["detach", "-quiet", "-force"])
                .arg(&self.root)
                .status();
        } else {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// A titled composer lead, its first turn done, so the header naming it is fixed.
async fn start_lead(j: &mut Journey, c: &RpcClient, ws: &str) -> String {
    let (session, _prompt, _stream_id, _events) = c
        .start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            "E2E_START".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                permission_mode: Some(PermissionMode::Default),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.alias(&session.id, "$LEAD");
    j.call(
        c,
        Request::SetSessionTitle {
            session_id: session.id.clone(),
            title: Some("Lead".into()),
        },
    )
    .await
    .expect("set_session_title");
    j.call(
        c,
        Request::LaunchAndConverse {
            session_id: session.id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let log = c
            .get_session_log(session.id.clone())
            .await
            .expect("get_session_log");
        if log
            .iter()
            .any(|e| matches!(e.event, SessionEvent::TurnDone { .. }))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    session.id
}

/// The spawner reads its PTY child's prompt and answers it, within its own mode's ceiling.
async fn answers_prompts(
    j: &mut Journey,
    c: &RpcClient,
    sandbox: &Sandbox,
    mcp: &mut McpDriver,
    ws: &str,
    lead: &str,
    terminal: &str,
) {
    let stdin = launch_log(sandbox, terminal).join("stdin.log");
    let decisions = launch_log(sandbox, terminal).join("decisions.log");
    let answer = |prompt_id: &str, option: u32| json!({ "terminal_id": terminal, "prompt_id": prompt_id, "option": option });

    j.step("read_prompt shows a PTY child's permission prompt as its hook holds it");
    type_line(c, terminal, "ask").await;
    let asking = reaches(c, ws, terminal, Some(PtyAgentState::AwaitingPermission)).await;
    let prompt = parsed(
        &mcp.call("read_prompt", json!({ "terminal_id": terminal }))
            .await,
    );
    let id = text(&prompt, "/promptId");
    let options = prompt["options"].clone();
    j.guard(
        "the prompt reads as a Bash permission with its command, and options 1 Yes and 2 No",
        asking
            && !id.is_empty()
            && prompt["kind"] == json!("permission")
            && prompt["tool"] == json!("Bash")
            && text(&prompt, "/text").contains("rm -rf build")
            && options == json!([{ "number": 1, "label": "Yes" }, { "number": 2, "label": "No" }]),
        json!({ "asking": asking, "kind": prompt["kind"], "tool": prompt["tool"], "options": options, "error": prompt.get("error") }),
    );

    j.step("a default-mode spawner can't approve, and a wrong option or prompt is refused");
    let above = tool_text(&mcp.call("answer_prompt", answer(&id, 1)).await);
    set_mode(j, c, lead, PermissionMode::Auto).await;
    let missing = tool_text(&mcp.call("answer_prompt", answer(&id, 3)).await);
    let stale = tool_text(
        &mcp.call("answer_prompt", answer("0000000000000000", 1))
            .await,
    );
    let untouched = lines(&stdin).last().map(String::as_str) == Some("ask");
    j.guard(
        "approval above the spawner's default mode is denied; option 3 doesn't exist; a prompt id it never read is already gone; no key reached the agent",
        above.starts_with("agent_control_denied")
            && missing.starts_with("prompt_not_found")
            && stale.starts_with("prompt_answered")
            && untouched,
        json!({ "aboveCeiling": code(&above), "noOption": code(&missing), "otherPrompt": code(&stale), "untouched": untouched }),
    );

    j.step("an auto-mode spawner answers yes, and the tool runs");
    let yes = mcp.call("answer_prompt", answer(&id, 1)).await;
    let ran = eventually(IO, || {
        lines(&decisions).last().map(String::as_str) == Some("allow")
    })
    .await;
    let idle = reaches(c, ws, terminal, Some(PtyAgentState::Idle)).await;
    let again = tool_text(&mcp.call("answer_prompt", answer(&id, 1)).await);
    let keyless = lines(&stdin).last().map(String::as_str) == Some("ask");
    j.guard(
        "the answer reaches the held hook as allow with no key typed, the approved tool's hooks idle the agent, and a second answer finds it already answered",
        !tool_failed(&yes) && ran && keyless && idle && again.starts_with("prompt_answered"),
        json!({ "answered": tool_text(&yes), "ran": ran, "keyless": keyless, "idle": idle, "again": code(&again) }),
    );

    j.step("the person answers first, and the spawner hears it was already answered");
    type_line(c, terminal, "ask").await;
    reaches(c, ws, terminal, Some(PtyAgentState::AwaitingPermission)).await;
    let read = parsed(
        &mcp.call("read_prompt", json!({ "terminal_id": terminal }))
            .await,
    );
    let id = text(&read, "/promptId");
    keys(c, terminal, "\r").await;
    let person = eventually(IO, || {
        lines(&stdin).last().map(String::as_str) == Some("yes")
    })
    .await;
    let late = tool_text(&mcp.call("answer_prompt", answer(&id, 2)).await);
    let one = lines(&stdin).iter().filter(|l| l.as_str() == "no").count() == 0
        && lines(&decisions).len() == 1;
    j.guard(
        "the person's Enter answers it, and the spawner's later No is refused as already answered without a key",
        person && late.starts_with("prompt_answered") && one,
        json!({ "personAnswered": person, "late": code(&late), "noKeyFromSpawner": one }),
    );

    j.step("the spawner answers no, and the agent settles without running the tool");
    reaches(c, ws, terminal, Some(PtyAgentState::Idle)).await;
    type_line(c, terminal, "ask").await;
    reaches(c, ws, terminal, Some(PtyAgentState::AwaitingPermission)).await;
    let read = parsed(
        &mcp.call("read_prompt", json!({ "terminal_id": terminal }))
            .await,
    );
    let no = mcp
        .call("answer_prompt", answer(&text(&read, "/promptId"), 2))
        .await;
    let denied = eventually(IO, || {
        lines(&decisions).last().map(String::as_str) == Some("deny")
    })
    .await;
    let settled = reaches(c, ws, terminal, Some(PtyAgentState::Idle)).await;
    j.guard(
        "the deny reaches the held hook, and the agent leaves awaiting_permission",
        !tool_failed(&no) && denied && settled,
        json!({ "answered": tool_text(&no), "denied": denied, "settled": settled }),
    );

    j.step("the spawner answers its PTY child's question, which no hook holds");
    type_line(c, terminal, "question-ask").await;
    reaches(c, ws, terminal, Some(PtyAgentState::AwaitingPermission)).await;
    let read = parsed(
        &mcp.call("read_prompt", json!({ "terminal_id": terminal }))
            .await,
    );
    let picked = mcp
        .call("answer_prompt", answer(&text(&read, "/promptId"), 2))
        .await;
    let chose = eventually(IO, || {
        lines(&stdin).last().map(String::as_str) == Some("pick 2")
    })
    .await;
    j.guard(
        "a question reads with its options and the spawner picks the second",
        read["kind"] == json!("question")
            && read["options"] == json!([{ "number": 1, "label": "This" }, { "number": 2, "label": "That" }])
            && !tool_failed(&picked)
            && chose,
        json!({ "kind": read["kind"], "options": read["options"], "answered": tool_text(&picked), "chose": chose }),
    );

    j.step("a PTY agent the person launched is not the spawner's to read or answer");
    let (own, _events) = launch_pty(c, ws, "claude-code").await;
    let own = own.terminal_id;
    j.alias(&own, "$PERSONS");
    reaches(c, ws, &own, Some(PtyAgentState::Idle)).await;
    type_line(c, &own, "ask").await;
    reaches(c, ws, &own, Some(PtyAgentState::AwaitingPermission)).await;
    let read = tool_text(&mcp.call("read_prompt", json!({ "terminal_id": own })).await);
    let answered = tool_text(
        &mcp.call(
            "answer_prompt",
            json!({ "terminal_id": own, "prompt_id": "0000000000000000", "option": 2 }),
        )
        .await,
    );
    let untouched = lines(&launch_log(sandbox, &own).join("stdin.log")) == ["ask"];
    j.guard(
        "read_prompt and answer_prompt on someone else's agent are refused, and nothing is typed",
        read.starts_with("agent_control_denied")
            && answered.starts_with("agent_control_denied")
            && untouched,
        json!({ "read": code(&read), "answer": code(&answered), "untouched": untouched }),
    );
    let _ = c.terminal_close(own).await;
    set_mode(j, c, lead, PermissionMode::Default).await;
}

/// A refusal's code, the part before `: `.
fn code(refusal: &str) -> &str {
    refusal.split(':').next().unwrap_or_default()
}

/// The MCP face under the lead's launch env, initialized.
async fn driver(j: &mut Journey, sandbox: &Sandbox, session_id: &str) -> McpDriver {
    eventually(IO, || {
        !env_var(&agent_env(sandbox, session_id), "HYPRLAYER_AGENT_TOKEN").is_empty()
    })
    .await;
    let env = agent_env(sandbox, session_id);
    j.alias(env_var(&env, "HYPRLAYER_AGENT_TOKEN"), "$LEAD_TOKEN");
    let mut mcp = McpDriver::start(&env, false);
    mcp.initialize("2025-06-18").await;
    mcp
}

async fn set_mode(j: &mut Journey, c: &RpcClient, session_id: &str, mode: PermissionMode) {
    j.call(
        c,
        Request::SetSessionPermissionMode {
            session_id: session_id.to_string(),
            mode: Some(mode),
        },
    )
    .await
    .expect("set_session_permission_mode");
}

/// A draft plan indexed in the project's thoughts; returns its path.
async fn write_plan(j: &mut Journey, c: &RpcClient, project: &str) -> String {
    let meta = j
        .call(
            c,
            Request::CreateDoc {
                input: CreateDocumentRequest {
                    project_repo_path: Some(project.to_string()),
                    scope: "shared".into(),
                    doc_type: "plan".into(),
                    title: "Spawned plan".into(),
                    date: "2026-01-01".into(),
                    ticket: None,
                    tags: vec![],
                },
            },
        )
        .await
        .expect("create_doc");
    let path = j
        .call(
            c,
            Request::ResolveDocPath {
                id: text(&meta, "/id"),
            },
        )
        .await
        .expect("resolve_doc_path");
    let path = text(&path, "");
    if let Some(dir) = Path::new(&path).parent().and_then(Path::parent) {
        j.alias(dir.display().to_string(), "$SHARED");
    }
    std::fs::write(&path, PLAN).expect("write the plan");
    path
}

fn plan_status(plan: &str) -> String {
    std::fs::read_to_string(plan)
        .ok()
        .and_then(|doc| {
            doc.lines()
                .find_map(|l| l.strip_prefix("status: ").map(str::to_string))
        })
        .unwrap_or_default()
}

fn alive(pid: &str) -> bool {
    !pid.is_empty()
        && std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
}

async fn keys(c: &RpcClient, terminal: &str, keys: &str) {
    c.terminal_write(terminal.to_string(), keystrokes(keys))
        .await
        .expect("terminal_write");
}

fn terminal_of(result: &Value) -> String {
    text(&parsed(result), "/terminalId")
}

fn wake_id(result: &Value) -> String {
    text(&parsed(result), "/wake/id")
}

async fn pty_state(c: &RpcClient, ws: &str, terminal: &str) -> Option<PtyAgentState> {
    c.list_pty_agents(Some(ws.to_string()))
        .await
        .expect("list_pty_agents")
        .into_iter()
        .find(|a| a.terminal_id == terminal)
        .map(|a| a.state)
}

async fn reaches(c: &RpcClient, ws: &str, terminal: &str, want: Option<PtyAgentState>) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        if pty_state(c, ws, terminal).await == want {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

/// The first user turn in the lead's log that contains `needle`.
async fn lead_turn(c: &RpcClient, lead: &str, needle: &str) -> Option<String> {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let found = c
            .get_session_log(lead.to_string())
            .await
            .expect("get_session_log")
            .into_iter()
            .find_map(|e| match e.event {
                SessionEvent::UserMessage { text, .. } if text.contains(needle) => Some(text),
                _ => None,
            });
        if found.is_some() {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

fn flag_value(argv: &[String], flag: &str) -> Option<String> {
    argv.iter()
        .position(|a| a == flag)
        .and_then(|i| argv.get(i + 1).cloned())
}

/// The `--model` the spawned session's first launch named, from `goal_stub`'s `argv.log`.
async fn session_model(sandbox: &Sandbox, spawned: &Value) -> Option<String> {
    let id = spawned["sessionId"].as_str().unwrap_or_default();
    let log = sandbox.root.join("goal-control").join(id).join("argv.log");
    let read = || std::fs::read_to_string(&log).unwrap_or_default();
    eventually(IO, || !read().is_empty()).await;
    let first = read().lines().next().unwrap_or_default().to_string();
    let argv: Vec<String> = first.split_whitespace().map(str::to_string).collect();
    flag_value(&argv, "--model")
}

fn parsed(result: &Value) -> Value {
    if tool_failed(result) {
        return json!({ "error": tool_text(result) });
    }
    serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null)
}

/// A desktop that fits an agent tab and closes its socket: a dropped `RpcClient` stays connected.
async fn fit_and_disconnect(socket: &Path, terminal: &str, cols: u16, rows: u16) {
    let stream = UnixStream::connect(socket).await.expect("connect");
    let (rd, wr) = tokio::io::split(stream);
    let (mut reader, mut writer) = (FrameReader::new(rd), FrameWriter::new(wr));
    let hello = reader.next_control().await.expect("read hello");
    assert!(matches!(hello, Some(Control::Hello { .. })), "{hello:?}");
    writer
        .write_control(&Control::Hello {
            protocol_version: PROTOCOL_VERSION,
            build: None,
            version: None,
            features: Vec::new(),
            stream_window: None,
            os: None,
        })
        .await
        .expect("hello");
    writer
        .write_control(&Control::Request {
            id: 1,
            body: Request::AgentResize {
                terminal_id: terminal.to_string(),
                cols,
                rows,
            },
        })
        .await
        .expect("agent_resize");
    loop {
        match reader.next_control().await.expect("read the reply") {
            Some(Control::Response { id: 1, .. }) | None => return,
            Some(_) => continue,
        }
    }
}
