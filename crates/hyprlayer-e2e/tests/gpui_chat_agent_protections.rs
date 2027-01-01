use std::path::Path;
use std::time::Duration;

use hyprlayer_core::Harness;
use hyprlayer_core::agents::{
    AgentFile, AgentOverlay, AgentRule, AgentRuleAction, overlay_key, resolve_overlay,
};
use hyprlayer_core::settings::AppSettings;
use hyprlayer_desktop::features::workshop::Section;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};

const SETTLE: Duration = Duration::from_secs(30);

const OFFLINE_MD: &str = "\
---
name: offline-agent
description: Runs offline.
---
Stay offline.
";

const CONFINED_MD: &str = "\
---
name: confined-agent
description: Stays in the worktree.
---
Stay in the worktree.
";

const BOTH_MD: &str = "\
---
name: both-agent
description: Offline and confined.
---
Stay offline and confined.
";

const CLAUDE_LOCKED_MD: &str = "\
---
name: claude-locked
description: Offline and confined on Claude.
---
Locked on Claude.
";

const CODEX_BAD_RULE_MD: &str = "\
---
name: codex-bad-rule
description: Denies Write on Codex.
---
Bad rule on Codex.
";

fn composer(dump: &Value) -> Value {
    if let Some(c) = dump["session"]["composer"].as_object() {
        return Value::Object(c.clone());
    }
    let Some(panes) = dump["shell"]["tabs"]["panes"].as_array() else {
        return Value::Null;
    };
    for pane in panes {
        let active = pane["active"].as_u64();
        if let Some(tabs) = pane["tabs"].as_array() {
            for tab in tabs {
                if tab["id"].as_u64() == active && !tab["view"]["composer"].is_null() {
                    return tab["view"]["composer"].clone();
                }
            }
        }
    }
    Value::Null
}

fn menu_rows(dump: &Value) -> Vec<String> {
    composer(dump)["menu"]["rows"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|r| r.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn editor_view(dump: &Value) -> &Value {
    &dump["shell"]["workshop"]["view"]["editor"]
}

fn pick_agent(shell: &mut Shell, name: &str) {
    assert!(shell.click("composer:input"));
    shell.clear_field();
    shell.type_text(&format!("@{name}"));
    let (listed, _) = shell.wait(SETTLE, |d| {
        menu_rows(d).first().is_some_and(|r| r.contains(name))
    });
    assert!(listed, "agent {name} listed in @ menu");
    shell.key("enter");
}

#[test]
fn gpui_chat_agent_protections() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    goal_stub::control(&sandbox, "lifecycle", "");
    sandbox.stage_binary("opencode", Path::new(env!("CARGO_BIN_EXE_opencode_stub")));

    let mut j = Journey::new("gpui_chat_agent_protections", &sandbox);
    let repo = sandbox.fixture_repo(
        "demo",
        &[
            ("README.md", "# demo\n"),
            (".claude/agents/offline-agent.md", OFFLINE_MD),
            (".claude/agents/confined-agent.md", CONFINED_MD),
            (".claude/agents/both-agent.md", BOTH_MD),
            (".claude/agents/claude-locked.md", CLAUDE_LOCKED_MD),
            (".claude/agents/codex-bad-rule.md", CODEX_BAD_RULE_MD),
        ],
    );

    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));

    let agents: Vec<AgentFile> = io.handle().block_on(async {
        let current = j
            .call(&client, Request::GetAppSettings {})
            .await
            .expect("get_app_settings");
        let mut settings: AppSettings = serde_json::from_value(current).expect("decode settings");
        settings.providers.opencode.selected_models = vec!["opencode/stub-free".into()];
        let project_root = Some(Path::new(&project));
        let agents_val = j
            .call(
                &client,
                Request::ListAgentFiles {
                    project_path: Some(project.clone()),
                },
            )
            .await
            .expect("list_agent_files");
        let agents: Vec<AgentFile> = serde_json::from_value(agents_val).expect("decode agents");
        for a in &agents {
            let key = overlay_key(a, project_root);
            match a.name.as_str() {
                "offline-agent" => {
                    settings.agents.overlays.insert(
                        key,
                        AgentOverlay {
                            harness: Some(Harness::Opencode),
                            network: Some(false),
                            ..Default::default()
                        },
                    );
                }
                "confined-agent" => {
                    settings.agents.overlays.insert(
                        key,
                        AgentOverlay {
                            harness: Some(Harness::Opencode),
                            outside_worktree: Some(false),
                            ..Default::default()
                        },
                    );
                }
                "both-agent" => {
                    settings.agents.overlays.insert(
                        key,
                        AgentOverlay {
                            harness: Some(Harness::Opencode),
                            network: Some(false),
                            outside_worktree: Some(false),
                            ..Default::default()
                        },
                    );
                }
                "claude-locked" => {
                    settings.agents.overlays.insert(
                        key,
                        AgentOverlay {
                            network: Some(false),
                            outside_worktree: Some(false),
                            ..Default::default()
                        },
                    );
                }
                "codex-bad-rule" => {
                    settings.agents.overlays.insert(
                        key,
                        AgentOverlay {
                            harness: Some(Harness::Codex),
                            rules: vec![AgentRule {
                                id: "r1".into(),
                                action: AgentRuleAction::Deny,
                                pattern: "Write(*)".into(),
                            }],
                            ..Default::default()
                        },
                    );
                }
                _ => {}
            }
        }
        j.call(&client, Request::SetAppSettings { settings })
            .await
            .expect("set_app_settings");
        agents
    });

    let ws = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Feature"));
    let ws_id = text(&ws, "/item/id");

    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    let ws_row = format!("workstreams:{ws_id}");
    let (ready, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == "connected" && painted(d, &project_row)
    });
    assert!(ready, "connected and project listed");
    assert!(shell.click(&project_row));
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &ws_row));
    assert!(listed, "workstream listed");
    assert!(shell.click(&ws_row));
    let (opened, _) = shell.wait(SETTLE, |d| painted(d, "composer:input"));
    assert!(opened, "composer painted");

    j.step(
        "offline agent on OpenCode blocks Send by button, key, and queue and shows Allow network",
    );
    pick_agent(&mut shell, "offline-agent");
    shell.type_text("Check offline block");
    let (offline_warn, d_offline) = shell.wait(SETTLE, |d| {
        painted(d, "composer:agent-warn")
            && painted(d, "composer:agent-warn:allow-network")
            && composer(d)["agentBlock"]["message"] == "OpenCode can't keep this agent offline"
            && composer(d)["agentBlock"]["canAllowNetwork"] == true
    });
    let _ = shell.click("composer:send");
    shell.key("enter");
    shell.key(if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    let sessions_after_blocked = io
        .handle()
        .block_on(client.list_sessions(ws_id.clone()))
        .expect("list_sessions");
    let blocked_send_no_session =
        sessions_after_blocked.is_empty() && shell.dump()["session"].is_null();
    j.guard(
        "offline agent on OpenCode shows warn line with Allow network and blocks all sends",
        offline_warn && blocked_send_no_session,
        json!({
            "warn": composer(&d_offline)["agentBlock"],
            "allowButton": painted(&d_offline, "composer:agent-warn:allow-network"),
            "sessions": sessions_after_blocked.len(),
        }),
    );

    j.step("changing provider updates the warn line at once");
    assert!(shell.click("status:model"));
    let (claude_menu, _) = shell.wait(SETTLE, |d| painted(d, "status:model:claude:sonnet"));
    assert!(claude_menu, "Claude model listed in status bar");
    assert!(shell.click("status:model:claude:sonnet"));
    let (claude_updated, d_claude) = shell.wait(SETTLE, |d| {
        if cfg!(windows) {
            composer(d)["agentBlock"]["message"]
                == "Claude on Windows can't keep this agent offline"
        } else {
            !painted(d, "composer:agent-warn") && composer(d)["agentBlock"].is_null()
        }
    });
    assert!(shell.click("status:model"));
    let (oc_menu, _) = shell.wait(SETTLE, |d| {
        painted(d, "status:model:opencode:opencode/stub-free")
    });
    assert!(oc_menu, "OpenCode model listed in status bar");
    assert!(shell.click("status:model:opencode:opencode/stub-free"));
    let (oc_restored, d_back_oc) = shell.wait(SETTLE, |d| {
        painted(d, "composer:agent-warn")
            && painted(d, "composer:agent-warn:allow-network")
            && composer(d)["agentBlock"]["message"] == "OpenCode can't keep this agent offline"
    });
    j.guard(
        "switching provider clears and restores the warn line immediately",
        claude_updated && oc_restored,
        json!({
            "claudeClearOrWin": claude_updated,
            "claudeBlockNull": composer(&d_claude)["agentBlock"].is_null() == !cfg!(windows),
            "opencodeRestored": composer(&d_back_oc)["agentBlock"]["message"],
        }),
    );

    j.step("Allow network unblocks one chat only and never edits the saved agent");
    assert!(shell.click("composer:agent-warn:allow-network"));
    let (unblocked, _) = shell.wait(SETTLE, |d| {
        !painted(d, "composer:agent-warn")
            && composer(d)["agentBlock"].is_null()
            && composer(d)["allowNetwork"] == true
    });
    assert!(shell.click("status:model"));
    let (claude_after_allow, _) = shell.wait(SETTLE, |d| painted(d, "status:model:claude:sonnet"));
    assert!(
        claude_after_allow,
        "Claude model listed after Allow network"
    );
    assert!(shell.click("status:model:claude:sonnet"));
    let (cleared_on_switch, _) = shell.wait(SETTLE, |d| composer(d)["allowNetwork"] != true);
    assert!(shell.click("status:model"));
    let (oc_after_switch, _) = shell.wait(SETTLE, |d| {
        painted(d, "status:model:opencode:opencode/stub-free")
    });
    assert!(oc_after_switch, "OpenCode model listed after switch back");
    assert!(shell.click("status:model:opencode:opencode/stub-free"));
    let (reblocked_after_switch, _) = shell.wait(SETTLE, |d| {
        painted(d, "composer:agent-warn") && painted(d, "composer:agent-warn:allow-network")
    });
    assert!(shell.click("composer:agent-warn:allow-network"));
    let (reunblocked, _) = shell.wait(SETTLE, |d| {
        !painted(d, "composer:agent-warn")
            && composer(d)["agentBlock"].is_null()
            && composer(d)["allowNetwork"] == true
    });
    assert!(shell.click("composer:send"));
    let (started, d_started) = shell.wait(SETTLE, |d| !d["session"].is_null());
    let started_id = d_started["session"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let (row_allow_network, overlay_still_offline) = io.handle().block_on(async {
        let rows = client
            .list_sessions(ws_id.clone())
            .await
            .expect("list_sessions");
        let row = rows
            .into_iter()
            .find(|r| r.id == started_id)
            .expect("started session row");
        let settings = client.get_app_settings().await.expect("get_app_settings");
        let offline_file = agents
            .iter()
            .find(|a| a.name == "offline-agent")
            .expect("offline-agent file");
        let overlay = resolve_overlay(
            &settings.agents.overlays,
            offline_file,
            Some(Path::new(&project)),
        );
        (
            row.harness == Harness::Opencode && row.allow_network,
            overlay.network == Some(false),
        )
    });
    shell.chord("tab.new");
    let (new_tab_open, _) = shell.wait(SETTLE, |d| {
        d["session"].is_null() && painted(d, "composer:input")
    });
    assert!(new_tab_open, "new chat tab opened");
    pick_agent(&mut shell, "offline-agent");
    let (blocked_again, _) = shell.wait(SETTLE, |d| {
        painted(d, "composer:agent-warn")
            && painted(d, "composer:agent-warn:allow-network")
            && composer(d)["agentBlock"]["message"] == "OpenCode can't keep this agent offline"
    });
    j.guard(
        "Allow network starts this chat with allow_network, keeps agent offline, and blocks the next chat",
        unblocked
            && cleared_on_switch
            && reblocked_after_switch
            && reunblocked
            && started
            && row_allow_network
            && overlay_still_offline
            && blocked_again,
        json!({
            "unblocked": unblocked && cleared_on_switch && reblocked_after_switch && reunblocked,
            "started": started,
            "rowAllowNetwork": row_allow_network,
            "overlayStillOffline": overlay_still_offline,
            "nextChatBlocked": blocked_again,
        }),
    );

    j.step(
        "confined and combined protections show only the warn line with no Allow network button",
    );
    pick_agent(&mut shell, "confined-agent");
    shell.type_text("Check confined block");
    let (confined_warn, d_confined) = shell.wait(SETTLE, |d| {
        painted(d, "composer:agent-warn")
            && !painted(d, "composer:agent-warn:allow-network")
            && composer(d)["agentBlock"]["message"]
                == "OpenCode can't keep this agent in the worktree"
            && composer(d)["agentBlock"]["canAllowNetwork"] == false
    });
    let _ = shell.click("composer:send");
    shell.key("enter");
    let count_after_confined = io
        .handle()
        .block_on(client.list_sessions(ws_id.clone()))
        .expect("list_sessions")
        .len();
    pick_agent(&mut shell, "both-agent");
    let (both_warn, d_both) = shell.wait(SETTLE, |d| {
        painted(d, "composer:agent-warn")
            && !painted(d, "composer:agent-warn:allow-network")
            && composer(d)["agentBlock"]["message"]
                == "OpenCode can't keep this agent offline or in the worktree"
            && composer(d)["agentBlock"]["canAllowNetwork"] == false
    });
    j.guard(
        "stay-in-worktree and combined offline+worktree blocks show no Allow network button and block Send",
        confined_warn && count_after_confined == 1 && both_warn,
        json!({
            "confined": composer(&d_confined)["agentBlock"],
            "confinedAllowButton": painted(&d_confined, "composer:agent-warn:allow-network"),
            "both": composer(&d_both)["agentBlock"],
            "bothAllowButton": painted(&d_both, "composer:agent-warn:allow-network"),
            "sessions": count_after_confined,
        }),
    );

    j.step("Workshop drops Blocked where protections work and warns plainly where they do not");
    shell.nav(|n, _, cx| n.open_workshop(Section::Agents, Some(project.clone()), cx));
    let claude_locked_row = format!(
        "agent-row:{}",
        agents
            .iter()
            .find(|a| a.name == "claude-locked")
            .expect("claude-locked")
            .path
    );
    let offline_row = format!(
        "agent-row:{}",
        agents
            .iter()
            .find(|a| a.name == "offline-agent")
            .expect("offline-agent")
            .path
    );
    let codex_bad_row = format!(
        "agent-row:{}",
        agents
            .iter()
            .find(|a| a.name == "codex-bad-rule")
            .expect("codex-bad-rule")
            .path
    );
    let (ws_open, _) = shell.wait(SETTLE, |d| {
        painted(d, &claude_locked_row) && painted(d, &offline_row) && painted(d, &codex_bad_row)
    });
    assert!(ws_open, "Workshop agents listed");

    assert!(shell.click(&claude_locked_row));
    let (cl_sel, _) = shell.wait(SETTLE, |d| painted(d, "agent-editor-tab:permissions"));
    assert!(cl_sel, "claude-locked selected");
    assert!(shell.click("agent-editor-tab:permissions"));
    let (cl_perm, d_cl) = shell.wait(SETTLE, |d| {
        editor_view(d)["name"] == "claude-locked" && editor_view(d)["tab"] == "permissions"
    });
    let claude_expected_blocked = cfg!(windows);
    let claude_ok = cl_perm
        && editor_view(&d_cl)["helperBlocked"] == claude_expected_blocked
        && painted(&d_cl, "agent-helper-blocked") == claude_expected_blocked;

    assert!(shell.click(&offline_row));
    let (off_sel, _) = shell.wait(SETTLE, |d| editor_view(d)["name"] == "offline-agent");
    assert!(off_sel, "offline-agent selected");
    assert!(shell.click("agent-editor-tab:permissions"));
    let (off_perm, d_off) = shell.wait(SETTLE, |d| {
        editor_view(d)["name"] == "offline-agent"
            && editor_view(d)["tab"] == "permissions"
            && painted(d, "agent-helper-blocked")
    });
    assert!(shell.click("agent-network"));
    let (off_unblocked, _) = shell.wait(SETTLE, |d| {
        editor_view(d)["name"] == "offline-agent" && !painted(d, "agent-helper-blocked")
    });
    let opencode_blocked_ok =
        off_perm && editor_view(&d_off)["helperBlocked"] == true && off_unblocked;

    assert!(shell.click(&codex_bad_row));
    let (cx_sel, _) = shell.wait(SETTLE, |d| editor_view(d)["name"] == "codex-bad-rule");
    assert!(cx_sel, "codex-bad-rule selected");
    assert!(shell.click("agent-editor-tab:permissions"));
    let (cx_perm, d_cx) = shell.wait(SETTLE, |d| {
        editor_view(d)["name"] == "codex-bad-rule"
            && editor_view(d)["tab"] == "permissions"
            && painted(d, "agent-helper-blocked")
    });
    let codex_blocked_ok = cx_perm && editor_view(&d_cx)["helperBlocked"] == true;

    j.guard(
        "Workshop clears Blocked on supported Claude protections and shows warning on unsupported OpenCode and Codex rules",
        claude_ok && opencode_blocked_ok && codex_blocked_ok,
        json!({
            "claudeMatchesPlatform": claude_ok,
            "opencodeBlocked": opencode_blocked_ok,
            "codexRuleBlocked": codex_blocked_ok,
        }),
    );

    j.finish();
}
