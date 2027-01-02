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
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, agy_stub, json, text};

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

const CODEX_ASK_RULE_MD: &str = "\
---
name: codex-ask-rule
description: Ask rule on Codex.
---
Ask rule on Codex.
";

const CODEX_OFFLINE_MD: &str = "\
---
name: codex-offline
description: Offline agent on Codex.
---
Stay offline on Codex.
";

const CODEX_SKILLS_MD: &str = "\
---
name: codex-skills
description: Restricts skills on Codex.
---
Skills restricted on Codex.
";

const OC_SUPPORTED_RULES_MD: &str = "\
---
name: oc-supported-rules
description: MultiEdit and WebFetch domain rules on OpenCode.
---
Supported rules on OpenCode.
";

const RULE_ASK_MD: &str = "\
---
name: rule-ask-agent
description: Asks on cargo publish and denies git push.
---
Ask on cargo publish.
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
    let _agy = agy_stub::stage(&sandbox, env!("CARGO_BIN_EXE_agy_stub"));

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
            (".claude/agents/codex-ask-rule.md", CODEX_ASK_RULE_MD),
            (".claude/agents/codex-offline.md", CODEX_OFFLINE_MD),
            (".claude/agents/codex-skills.md", CODEX_SKILLS_MD),
            (
                ".claude/agents/oc-supported-rules.md",
                OC_SUPPORTED_RULES_MD,
            ),
            (".claude/agents/rule-ask-agent.md", RULE_ASK_MD),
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
                "codex-ask-rule" => {
                    settings.agents.overlays.insert(
                        key,
                        AgentOverlay {
                            harness: Some(Harness::Codex),
                            rules: vec![AgentRule {
                                id: "r1".into(),
                                action: AgentRuleAction::Ask,
                                pattern: "Bash(touch:*)".into(),
                            }],
                            ..Default::default()
                        },
                    );
                }
                "codex-offline" => {
                    settings.agents.overlays.insert(
                        key,
                        AgentOverlay {
                            harness: Some(Harness::Codex),
                            network: Some(false),
                            ..Default::default()
                        },
                    );
                }
                "codex-skills" => {
                    settings.agents.overlays.insert(
                        key,
                        AgentOverlay {
                            harness: Some(Harness::Codex),
                            restrict_skills: Some(true),
                            ..Default::default()
                        },
                    );
                }
                "oc-supported-rules" => {
                    settings.agents.overlays.insert(
                        key,
                        AgentOverlay {
                            harness: Some(Harness::Opencode),
                            rules: vec![
                                AgentRule {
                                    id: "r1".into(),
                                    action: AgentRuleAction::Deny,
                                    pattern: "MultiEdit".into(),
                                },
                                AgentRule {
                                    id: "r2".into(),
                                    action: AgentRuleAction::Deny,
                                    pattern: "WebFetch(domain:example.com)".into(),
                                },
                            ],
                            ..Default::default()
                        },
                    );
                }
                "rule-ask-agent" => {
                    settings.agents.overlays.insert(
                        key,
                        AgentOverlay {
                            rules: vec![
                                AgentRule {
                                    id: "r-ask-publish".into(),
                                    action: AgentRuleAction::Ask,
                                    pattern: "Bash(cargo publish:*)".into(),
                                },
                                AgentRule {
                                    id: "r-deny-push".into(),
                                    action: AgentRuleAction::Deny,
                                    pattern: "Bash(git push:*)".into(),
                                },
                            ],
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
    shell.resize(1280.0, 2000.0);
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

    j.step("Codex Ask rule and Codex Default+sandbox mode block Send, and choosing Accept edits clears the second");
    pick_agent(&mut shell, "codex-ask-rule");
    let (codex_ask_warn, d_cx_ask) = shell.wait(SETTLE, |d| {
        painted(d, "composer:agent-warn")
            && !painted(d, "composer:agent-warn:allow-network")
            && composer(d)["agentBlock"]["message"]
                == "Codex can't ask before the commands this agent's rules name. Use another provider, or change those rules to Deny."
    });
    pick_agent(&mut shell, "codex-offline");
    let expected_cx_default = if cfg!(windows) {
        "Codex on Windows can't keep this agent offline"
    } else {
        "Codex can't ask first and keep this agent's limits. Choose Accept edits, or use another provider."
    };
    let (codex_default_warn, d_cx_def) = shell.wait(SETTLE, |d| {
        painted(d, "composer:agent-warn")
            && composer(d)["agentBlock"]["message"] == expected_cx_default
    });
    assert!(shell.click("status:permission"));
    let (perm_menu_open, _) = shell.wait(SETTLE, |d| painted(d, "status:permission:acceptEdits"));
    assert!(perm_menu_open, "permission menu opened");
    assert!(shell.click("status:permission:acceptEdits"));
    let (codex_accept_cleared, _) = shell.wait(SETTLE, |d| {
        if cfg!(windows) {
            composer(d)["agentBlock"]["message"] == "Codex on Windows can't keep this agent offline"
        } else {
            !painted(d, "composer:agent-warn") && composer(d)["agentBlock"].is_null()
        }
    });
    j.guard(
        "Codex Ask rule and Default+sandbox warn lines block Send and Accept edits clears Default+sandbox",
        codex_ask_warn && codex_default_warn && codex_accept_cleared,
        json!({
            "codexAskWarn": composer(&d_cx_ask)["agentBlock"]["message"],
            "codexDefaultWarnMatchesPlatform": codex_default_warn,
            "codexDefaultAllowButtonMatchesPlatform": painted(&d_cx_def, "composer:agent-warn:allow-network") == cfg!(windows),
            "codexAcceptClearedOnUnix": codex_accept_cleared,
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
    let codex_ask_row = format!(
        "agent-row:{}",
        agents
            .iter()
            .find(|a| a.name == "codex-ask-rule")
            .expect("codex-ask-rule")
            .path
    );
    let codex_off_row = format!(
        "agent-row:{}",
        agents
            .iter()
            .find(|a| a.name == "codex-offline")
            .expect("codex-offline")
            .path
    );
    let codex_skills_row = format!(
        "agent-row:{}",
        agents
            .iter()
            .find(|a| a.name == "codex-skills")
            .expect("codex-skills")
            .path
    );
    let oc_rules_row = format!(
        "agent-row:{}",
        agents
            .iter()
            .find(|a| a.name == "oc-supported-rules")
            .expect("oc-supported-rules")
            .path
    );
    let (ws_open, _) = shell.wait(SETTLE, |d| {
        painted(d, &claude_locked_row)
            && painted(d, &offline_row)
            && painted(d, &codex_bad_row)
            && painted(d, &codex_ask_row)
            && painted(d, &codex_off_row)
            && painted(d, &codex_skills_row)
            && painted(d, &oc_rules_row)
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
    let opencode_blocked_ok = off_perm && editor_view(&d_off)["helperBlocked"] == true;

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

    assert!(shell.click(&codex_ask_row));
    let (cx_ask_sel, _) = shell.wait(SETTLE, |d| editor_view(d)["name"] == "codex-ask-rule");
    assert!(cx_ask_sel, "codex-ask-rule selected");
    assert!(shell.click("agent-editor-tab:permissions"));
    let (cx_ask_perm, d_cx_ask_ws) = shell.wait(SETTLE, |d| {
        editor_view(d)["name"] == "codex-ask-rule"
            && editor_view(d)["tab"] == "permissions"
            && painted(d, "agent-helper-blocked")
    });
    let codex_ask_ws_ok = cx_ask_perm && editor_view(&d_cx_ask_ws)["helperBlocked"] == true;

    assert!(shell.click(&codex_off_row));
    let (cx_off_sel, _) = shell.wait(SETTLE, |d| editor_view(d)["name"] == "codex-offline");
    assert!(cx_off_sel, "codex-offline selected");
    assert!(shell.click("agent-editor-tab:permissions"));
    let (cx_off_perm, _) = shell.wait(SETTLE, |d| {
        editor_view(d)["name"] == "codex-offline" && editor_view(d)["tab"] == "permissions"
    });
    assert!(cx_off_perm, "codex-offline permissions open");
    assert!(shell.click("agent-permission:default"));
    let (cx_off_def_blocked, _) = shell.wait(SETTLE, |d| {
        editor_view(d)["name"] == "codex-offline"
            && editor_view(d)["helperBlocked"] == true
            && painted(d, "agent-helper-blocked")
    });
    assert!(shell.click("agent-permission:acceptEdits"));
    let (cx_off_accept_cleared, _) = shell.wait(SETTLE, |d| {
        editor_view(d)["name"] == "codex-offline"
            && editor_view(d)["helperBlocked"] == claude_expected_blocked
            && painted(d, "agent-helper-blocked") == claude_expected_blocked
    });

    assert!(shell.click(&codex_skills_row));
    let (cx_skills_blocked, _) = shell.wait(SETTLE, |d| {
        editor_view(d)["name"] == "codex-skills"
            && editor_view(d)["helperBlocked"] == true
            && painted(d, "agent-helper-blocked")
    });

    assert!(shell.click(&oc_rules_row));
    let (oc_rules_unblocked, _) = shell.wait(SETTLE, |d| {
        editor_view(d)["name"] == "oc-supported-rules"
            && editor_view(d)["helperBlocked"] == false
            && !painted(d, "agent-helper-blocked")
    });

    j.guard(
        "Workshop clears Blocked on supported Claude protections and shows warning on unsupported OpenCode and Codex rules",
        claude_ok
            && opencode_blocked_ok
            && codex_blocked_ok
            && codex_ask_ws_ok
            && cx_off_def_blocked
            && cx_off_accept_cleared
            && cx_skills_blocked
            && oc_rules_unblocked,
        json!({
            "claudeMatchesPlatform": claude_ok,
            "opencodeBlocked": opencode_blocked_ok,
            "codexRuleBlocked": codex_blocked_ok,
            "codexAskBlocked": codex_ask_ws_ok,
            "codexDefaultBlocked": cx_off_def_blocked,
            "codexAcceptCleared": cx_off_accept_cleared,
            "codexSkillsBlocked": cx_skills_blocked,
            "opencodeSupportedRulesUnblocked": oc_rules_unblocked,
        }),
    );

    j.step("Allow for this agent approves ordinary commands but still asks for rules on Claude, OpenCode, and Antigravity");
    let send_msg = |shell: &mut Shell, body: &str| {
        assert!(shell.click("composer:input"));
        shell.type_text(body);
        assert!(shell.click("composer:send"));
    };
    let wait_turn_idle = |shell: &mut Shell, min_turns: usize| {
        let (done, dump) = shell.wait(SETTLE, |d| {
            let users = d["session"]["rows"].as_array().map_or(0, |rows| {
                rows.iter().filter(|r| r["kind"] == "user").count()
            });
            users >= min_turns
                && d["session"]["streaming"] == false
                && d["session"]["state"] != "awaiting_permission"
                && d["session"]["pendingPermission"].is_null()
        });
        assert!(done, "turn {min_turns} settled idle: {}", dump["session"]);
        dump
    };
    let wait_open_perm = |shell: &mut Shell, expected_cmd: &str| {
        let (asked, dump) = shell.wait(SETTLE, |d| {
            d["session"]["state"] == "awaiting_permission"
                && d["session"]["pendingPermission"]["input"]
                    .as_str()
                    .is_some_and(|i| i.contains(expected_cmd))
        });
        assert!(asked, "expected permission ask for {expected_cmd}");
        let req_id = text(&dump, "/session/pendingPermission/requestId");
        (req_id, dump)
    };
    let open_new_rule_tab = |shell: &mut Shell, model_id: &str| {
        shell.chord("tab.new");
        let (tab_ready, _) = shell.wait(SETTLE, |d| {
            d["session"].is_null() && painted(d, "composer:input")
        });
        assert!(tab_ready, "new tab opened for {model_id}");
        pick_agent(shell, "rule-ask-agent");
        assert!(shell.click("status:model"));
        let (model_listed, _) = shell.wait(SETTLE, |d| painted(d, model_id));
        assert!(model_listed, "{model_id} listed");
        assert!(shell.click(model_id));
        if !model_id.contains(":opencode:") {
            assert!(shell.click("status:permission"));
            let (perm_listed, _) = shell.wait(SETTLE, |d| painted(d, "status:permission:default"));
            assert!(perm_listed, "default permission listed");
            assert!(shell.click("status:permission:default"));
        }
    };

    shell.nav(|n, _, cx| n.open_workstream(&ws_id, cx));
    let (back_ws, _) = shell.wait(SETTLE, |d| painted(d, "composer:input"));
    assert!(back_ws, "returned to workstream");

    open_new_rule_tab(&mut shell, "status:model:claude:sonnet");
    send_msg(&mut shell, "E2E_ASK_PARALLEL: echo hi || cargo publish");
    let (both_waiting, d_both_wait) = shell.wait(SETTLE, |d| {
        painted(d, "permission:perm-1-0:session")
            && painted(d, "permission:perm-1-1:allow")
            && d["session"]["state"] == "awaiting_permission"
    });
    assert!(
        both_waiting,
        "both parallel Claude asks painted; session={} painted={:?}",
        d_both_wait["session"], d_both_wait["painted"]
    );
    let claude_rule_parallel_hides_session_btn =
        !painted(&shell.dump(), "permission:perm-1-1:session");
    assert!(shell.click("permission:perm-1-0:session"));
    let (parallel_rule_kept, d_par) = shell.wait(SETTLE, |d| {
        !painted(d, "permission:perm-1-0:allow")
            && painted(d, "permission:perm-1-1:allow")
            && d["session"]["state"] == "awaiting_permission"
    });
    let claude_parallel_rule_kept = parallel_rule_kept
        && !painted(&d_par, "permission:perm-1-1:session")
        && d_par["session"]["pendingPermission"]["requestId"] == "perm-1-1";
    assert!(
        claude_parallel_rule_kept,
        "clicking Allow for this agent on ordinary Bash must keep waiting rule ask open"
    );
    assert!(shell.click("permission:perm-1-1:allow"));
    wait_turn_idle(&mut shell, 1);

    send_msg(&mut shell, "E2E_ASK_CMD: echo second");
    let d_cl_ord = wait_turn_idle(&mut shell, 2);
    let claude_ordinary_auto_allowed = d_cl_ord["session"]["pendingPermission"].is_null();

    send_msg(&mut shell, "E2E_ASK_CMD: cargo publish --dry-run");
    let (cl_rule_id, d_cl_rule) = wait_open_perm(&mut shell, "cargo publish --dry-run");
    let claude_later_rule_asked = painted(&d_cl_rule, &format!("permission:{cl_rule_id}:allow"))
        && !painted(&d_cl_rule, &format!("permission:{cl_rule_id}:session"));
    assert!(shell.click(&format!("permission:{cl_rule_id}:allow")));
    wait_turn_idle(&mut shell, 3);

    send_msg(&mut shell, r#"E2E_ASK_CMD: eval "$cmd""#);
    let (cl_unreadable_id, d_cl_unread) = wait_open_perm(&mut shell, "eval");
    let claude_unreadable_asked = painted(
        &d_cl_unread,
        &format!("permission:{cl_unreadable_id}:allow"),
    ) && !painted(
        &d_cl_unread,
        &format!("permission:{cl_unreadable_id}:session"),
    );
    assert!(shell.click(&format!("permission:{cl_unreadable_id}:allow")));
    wait_turn_idle(&mut shell, 4);

    send_msg(&mut shell, "E2E_ASK_USER_RULE: echo user-rule");
    let (cl_user_id, d_cl_user) = wait_open_perm(&mut shell, "echo user-rule");
    let claude_user_rule_asked = painted(&d_cl_user, &format!("permission:{cl_user_id}:allow"))
        && !painted(&d_cl_user, &format!("permission:{cl_user_id}:session"));
    assert!(shell.click(&format!("permission:{cl_user_id}:allow")));
    wait_turn_idle(&mut shell, 5);

    send_msg(
        &mut shell,
        "E2E_ASK_HELPER: general-purpose || cargo publish",
    );
    let (cl_parent_helper_id, d_cl_parent_helper) = wait_open_perm(&mut shell, "cargo publish");
    let claude_parent_rule_on_helper_asked = painted(
        &d_cl_parent_helper,
        &format!("permission:{cl_parent_helper_id}:allow"),
    ) && !painted(
        &d_cl_parent_helper,
        &format!("permission:{cl_parent_helper_id}:session"),
    );
    assert!(shell.click(&format!("permission:{cl_parent_helper_id}:allow")));
    wait_turn_idle(&mut shell, 6);

    shell.chord("tab.new");
    let (plain_tab_ready, _) = shell.wait(SETTLE, |d| {
        d["session"].is_null() && painted(d, "composer:input")
    });
    assert!(plain_tab_ready, "new plain Claude tab opened");
    assert!(shell.click("status:model"));
    let (cl_m, _) = shell.wait(SETTLE, |d| painted(d, "status:model:claude:sonnet"));
    assert!(cl_m, "claude model listed for helper check");
    assert!(shell.click("status:model:claude:sonnet"));
    assert!(shell.click("status:permission"));
    let (cl_p, _) = shell.wait(SETTLE, |d| painted(d, "status:permission:default"));
    assert!(cl_p, "default permission listed for helper check");
    assert!(shell.click("status:permission:default"));
    send_msg(&mut shell, "E2E_ASK_CMD: echo parent-ordinary");
    let (p_ord_id, _) = wait_open_perm(&mut shell, "echo parent-ordinary");
    assert!(shell.click(&format!("permission:{p_ord_id}:session")));
    wait_turn_idle(&mut shell, 1);

    send_msg(
        &mut shell,
        "E2E_ASK_HELPER: rule-ask-agent || echo helper-ok",
    );
    let d_h_ord = wait_turn_idle(&mut shell, 2);
    let claude_helper_ordinary_auto_allowed = d_h_ord["session"]["pendingPermission"].is_null();

    send_msg(
        &mut shell,
        "E2E_ASK_HELPER: rule-ask-agent || cargo publish",
    );
    let (h_rule_id, d_h_rule) = wait_open_perm(&mut shell, "cargo publish");
    let claude_helper_rule_asked = painted(&d_h_rule, &format!("permission:{h_rule_id}:allow"))
        && !painted(&d_h_rule, &format!("permission:{h_rule_id}:session"));
    assert!(shell.click(&format!("permission:{h_rule_id}:allow")));
    wait_turn_idle(&mut shell, 3);

    send_msg(
        &mut shell,
        "E2E_ASK_HELPER: general-purpose || echo plain-helper-ok",
    );
    let d_h_plain = wait_turn_idle(&mut shell, 4);
    let claude_known_helper_no_rules_auto_allowed =
        d_h_plain["session"]["pendingPermission"].is_null();

    send_msg(
        &mut shell,
        "E2E_ASK_BG_HELPER: rule-ask-agent || cargo publish",
    );
    let (bg_rule_id, d_bg_rule) = wait_open_perm(&mut shell, "cargo publish");
    let claude_bg_helper_rule_asked =
        painted(&d_bg_rule, &format!("permission:{bg_rule_id}:allow"))
            && !painted(&d_bg_rule, &format!("permission:{bg_rule_id}:session"));
    assert!(shell.click(&format!("permission:{bg_rule_id}:allow")));
    wait_turn_idle(&mut shell, 5);

    send_msg(&mut shell, "E2E_ASK_UNKNOWN_HELPER: echo unknown-helper");
    let (unk_id, d_unk) = wait_open_perm(&mut shell, "unknown-helper");
    let claude_unknown_helper_asked = painted(&d_unk, &format!("permission:{unk_id}:allow"))
        && !painted(&d_unk, &format!("permission:{unk_id}:session"));
    assert!(shell.click(&format!("permission:{unk_id}:allow")));
    wait_turn_idle(&mut shell, 6);

    open_new_rule_tab(&mut shell, "status:model:opencode:opencode/stub-free");
    send_msg(&mut shell, "E2E_ASK_CMD: echo hi");
    let (oc_ord_id, d_oc_ord1) = wait_open_perm(&mut shell, "echo hi");
    assert!(painted(
        &d_oc_ord1,
        &format!("permission:{oc_ord_id}:session")
    ));
    assert!(shell.click(&format!("permission:{oc_ord_id}:session")));
    wait_turn_idle(&mut shell, 1);

    send_msg(&mut shell, "E2E_ASK_CMD: echo second");
    let d_oc_ord2 = wait_turn_idle(&mut shell, 2);
    let opencode_ordinary_auto_allowed = d_oc_ord2["session"]["pendingPermission"].is_null();

    send_msg(&mut shell, "E2E_ASK_CMD: cargo publish");
    let (oc_rule_id, d_oc_rule) = wait_open_perm(&mut shell, "cargo publish");
    let opencode_rule_asked = painted(&d_oc_rule, &format!("permission:{oc_rule_id}:allow"))
        && !painted(&d_oc_rule, &format!("permission:{oc_rule_id}:session"));
    assert!(shell.click(&format!("permission:{oc_rule_id}:allow")));
    wait_turn_idle(&mut shell, 3);

    let unreadable_platform_cmd = if cfg!(windows) {
        "iex $cmd"
    } else {
        r#"eval "$cmd""#
    };
    send_msg(
        &mut shell,
        &format!("E2E_ASK_CMD: {unreadable_platform_cmd}"),
    );
    let (oc_unread_id, d_oc_unread) = wait_open_perm(&mut shell, "$cmd");
    let opencode_unreadable_asked =
        painted(&d_oc_unread, &format!("permission:{oc_unread_id}:allow"))
            && !painted(&d_oc_unread, &format!("permission:{oc_unread_id}:session"));
    assert!(shell.click(&format!("permission:{oc_unread_id}:allow")));
    wait_turn_idle(&mut shell, 4);

    open_new_rule_tab(&mut shell, "status:model:antigravity:gemini-4-neon");
    send_msg(&mut shell, "E2E_HOOK_TEST run_command echo hi");
    let (agy_ord_id, d_agy_ord1) = wait_open_perm(&mut shell, "echo hi");
    assert!(painted(
        &d_agy_ord1,
        &format!("permission:{agy_ord_id}:session")
    ));
    assert!(shell.click(&format!("permission:{agy_ord_id}:session")));
    wait_turn_idle(&mut shell, 1);

    send_msg(&mut shell, "E2E_HOOK_TEST run_command echo second");
    let d_agy_ord2 = wait_turn_idle(&mut shell, 2);
    let agy_ordinary_auto_allowed = d_agy_ord2["session"]["pendingPermission"].is_null();

    send_msg(&mut shell, "E2E_HOOK_TEST run_command cargo publish");
    let (agy_rule_id, d_agy_rule) = wait_open_perm(&mut shell, "cargo publish");
    let agy_rule_asked = painted(&d_agy_rule, &format!("permission:{agy_rule_id}:allow"))
        && !painted(&d_agy_rule, &format!("permission:{agy_rule_id}:session"));
    assert!(shell.click(&format!("permission:{agy_rule_id}:allow")));
    wait_turn_idle(&mut shell, 3);

    j.guard(
        "Allow for this agent auto-approves ordinary commands and keeps rule asks open on Claude, OpenCode, and Antigravity",
        claude_rule_parallel_hides_session_btn
            && claude_parallel_rule_kept
            && claude_ordinary_auto_allowed
            && claude_later_rule_asked
            && claude_unreadable_asked
            && claude_user_rule_asked
            && claude_parent_rule_on_helper_asked
            && claude_helper_ordinary_auto_allowed
            && claude_helper_rule_asked
            && claude_known_helper_no_rules_auto_allowed
            && claude_bg_helper_rule_asked
            && claude_unknown_helper_asked
            && opencode_ordinary_auto_allowed
            && opencode_rule_asked
            && opencode_unreadable_asked
            && agy_ordinary_auto_allowed
            && agy_rule_asked,
        json!({
            "claudeRuleParallelHidesSessionBtn": claude_rule_parallel_hides_session_btn,
            "claudeParallelRuleKept": claude_parallel_rule_kept,
            "claudeOrdinaryAutoAllowed": claude_ordinary_auto_allowed,
            "claudeLaterRuleAsked": claude_later_rule_asked,
            "claudeUnreadableAsked": claude_unreadable_asked,
            "claudeUserRuleAsked": claude_user_rule_asked,
            "claudeParentRuleOnHelperAsked": claude_parent_rule_on_helper_asked,
            "claudeHelperOrdinaryAutoAllowed": claude_helper_ordinary_auto_allowed,
            "claudeHelperRuleAsked": claude_helper_rule_asked,
            "claudeKnownHelperNoRulesAutoAllowed": claude_known_helper_no_rules_auto_allowed,
            "claudeBgHelperRuleAsked": claude_bg_helper_rule_asked,
            "claudeUnknownHelperAsked": claude_unknown_helper_asked,
            "opencodeOrdinaryAutoAllowed": opencode_ordinary_auto_allowed,
            "opencodeRuleAsked": opencode_rule_asked,
            "opencodeUnreadableAsked": opencode_unreadable_asked,
            "agyOrdinaryAutoAllowed": agy_ordinary_auto_allowed,
            "agyRuleAsked": agy_rule_asked,
        }),
    );

    j.finish();
}
