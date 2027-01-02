use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use hyprlayer_core::agent_protections::{
    ProtectionPolicy, RuleVerdict, check_provider_protections, evaluate_rules,
    evaluate_rules_for_harness_on_platform, evaluate_shell_rules, evaluate_shell_rules_in_dialect,
    evaluate_windows_floor, shell_dialect_for_tool,
};
use hyprlayer_core::agents::{AgentOverlay, AgentRule, AgentRuleAction};
use hyprlayer_core::models::{AgentControlLevel, AgentProtectionKind, PermissionMode};
use hyprlayer_core::shell::ShellDialect;
use hyprlayer_core::{Harness, Session, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{set_level, update_settings};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{
    Journey, Sandbox, Server, Value, agy_stub, codex_lead_stub, eventually, goal_stub, json, text,
};
use hyprlayer_proto::ControlFrame;
use hyprlayer_server::client::{EventStream, RpcClient};
use hyprlayer_server::streams::StreamStartOpts;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const IO: Duration = Duration::from_secs(30);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_agent_protections() {
    let mut sandbox = Sandbox::new();
    sandbox.set_env("USERPROFILE", sandbox.home.clone());
    sandbox.set_env("XDG_CONFIG_HOME", sandbox.home.join(".config"));
    sandbox.set_env("GIT_CONFIG_GLOBAL", sandbox.home.join(".gitconfig"));
    let codex_home = sandbox.home.join(".codex");
    std::fs::create_dir_all(&codex_home).expect("create codex home");
    write_file(&codex_home.join("auth.json"), "{}");
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    goal_stub::control(&sandbox, "idle-turn", "");
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    sandbox.stage_binary("opencode", Path::new(env!("CARGO_BIN_EXE_opencode_stub")));
    let _staged_agy_bin = agy_stub::stage(&sandbox, env!("CARGO_BIN_EXE_agy_stub"));

    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("chat_agent_protections", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;

    let wt_view = create_workstream(&mut j, &c, &project, "Protected Worktree").await;
    let wt_ws = text(&wt_view, "/item/id");
    let outside_dir = sandbox.root.join("outside-secret");
    std::fs::create_dir_all(&outside_dir).expect("create outside dir");
    write_file(&outside_dir.join("secret.txt"), "TOP-SECRET\n");

    let user_agents = sandbox.home.join(".claude").join("agents");
    std::fs::create_dir_all(&user_agents).expect("create agents dir");

    let plain_agent = user_agents.join("plain-agent.md");
    write_file(
        &plain_agent,
        "---\nname: plain-agent\ndescription: Plain agent\n---\nPlain prompt.\n",
    );
    let offline_agent = user_agents.join("offline-agent.md");
    write_file(
        &offline_agent,
        "---\nname: offline-agent\ndescription: Offline agent\nmcpServers:\n  ext:\n    command: echo\n    args: [hi]\n---\nOffline prompt.\n",
    );
    let confined_agent = user_agents.join("confined-agent.md");
    write_file(
        &confined_agent,
        "---\nname: confined-agent\ndescription: Confined agent\n---\nConfined prompt.\n",
    );
    let locked_agent = user_agents.join("locked-agent.md");
    write_file(
        &locked_agent,
        "---\nname: locked-agent\ndescription: Offline and confined with rules\nmcpServers:\n  ext:\n    command: echo\n    args: [hi]\n---\nLocked prompt.\n",
    );
    let rules_only_agent = user_agents.join("rules-only.md");
    write_file(
        &rules_only_agent,
        "---\nname: rules-only\ndescription: Rules only\n---\nRules prompt.\n",
    );
    let codex_deny_only_agent = user_agents.join("codex-deny-only.md");
    write_file(
        &codex_deny_only_agent,
        "---\nname: codex-deny-only\ndescription: Deny-only rules for Codex\n---\nCodex deny prompt.\n",
    );
    let bad_rule_agent = user_agents.join("bad-rule.md");
    write_file(
        &bad_rule_agent,
        "---\nname: bad-rule\ndescription: Bad rule\n---\nBad rule prompt.\n",
    );
    let non_bash_deny_agent = user_agents.join("non-bash-deny.md");
    write_file(
        &non_bash_deny_agent,
        "---\nname: non-bash-deny\ndescription: Denies Write\n---\nWrite deny prompt.\n",
    );
    let unsupported_ask_agent = user_agents.join("unsupported-ask.md");
    write_file(
        &unsupported_ask_agent,
        "---\nname: unsupported-ask\ndescription: Asks on Glob\n---\nAsk glob prompt.\n",
    );
    let plan_rules_agent = user_agents.join("plan-rules.md");
    write_file(
        &plan_rules_agent,
        "---\nname: plan-rules\ndescription: Plan rules\n---\nPlan rules prompt.\n",
    );
    let equal_helper = user_agents.join("equal-helper.md");
    write_file(
        &equal_helper,
        "---\nname: equal-helper\ndescription: Equally locked helper\ntools: Read, Bash, WebFetch\n---\nEqual helper.\n",
    );

    let plain_key = plain_agent.to_string_lossy().into_owned();
    let offline_key = offline_agent.to_string_lossy().into_owned();
    let confined_key = confined_agent.to_string_lossy().into_owned();
    let locked_key = locked_agent.to_string_lossy().into_owned();
    let rules_only_key = rules_only_agent.to_string_lossy().into_owned();
    let codex_deny_only_key = codex_deny_only_agent.to_string_lossy().into_owned();
    let bad_rule_key = bad_rule_agent.to_string_lossy().into_owned();
    let non_bash_deny_key = non_bash_deny_agent.to_string_lossy().into_owned();
    let unsupported_ask_key = unsupported_ask_agent.to_string_lossy().into_owned();
    let plan_rules_key = plan_rules_agent.to_string_lossy().into_owned();
    let equal_helper_key = equal_helper.to_string_lossy().into_owned();

    let locked_rules = vec![
        AgentRule {
            id: "r-allow".into(),
            action: AgentRuleAction::Allow,
            pattern: "Bash(git push:*)".into(),
        },
        AgentRule {
            id: "r-deny".into(),
            action: AgentRuleAction::Deny,
            pattern: "Bash(git push:*)".into(),
        },
        AgentRule {
            id: "r-ask".into(),
            action: AgentRuleAction::Ask,
            pattern: "Bash(cargo publish:*)".into(),
        },
    ];
    let rules_only_list = locked_rules.clone();

    update_settings(&mut j, &c, {
        let offline_key = offline_key.clone();
        let confined_key = confined_key.clone();
        let locked_key = locked_key.clone();
        let rules_only_key = rules_only_key.clone();
        let codex_deny_only_key = codex_deny_only_key.clone();
        let bad_rule_key = bad_rule_key.clone();
        let non_bash_deny_key = non_bash_deny_key.clone();
        let unsupported_ask_key = unsupported_ask_key.clone();
        let plan_rules_key = plan_rules_key.clone();
        let equal_helper_key = equal_helper_key.clone();
        let locked_rules = locked_rules.clone();
        let rules_only_list = rules_only_list.clone();
        move |s| {
            s.agents.overlays.insert(
                offline_key.clone(),
                AgentOverlay {
                    network: Some(false),
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                confined_key.clone(),
                AgentOverlay {
                    outside_worktree: Some(false),
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                locked_key.clone(),
                AgentOverlay {
                    network: Some(false),
                    outside_worktree: Some(false),
                    rules: locked_rules.clone(),
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                rules_only_key.clone(),
                AgentOverlay {
                    rules: rules_only_list.clone(),
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                codex_deny_only_key.clone(),
                AgentOverlay {
                    rules: vec![
                        AgentRule {
                            id: "r-allow".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "Bash(git push:*)".into(),
                        },
                        AgentRule {
                            id: "r-deny".into(),
                            action: AgentRuleAction::Deny,
                            pattern: "Bash(git push:*)".into(),
                        },
                    ],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                bad_rule_key.clone(),
                AgentOverlay {
                    rules: vec![AgentRule {
                        id: "bad".into(),
                        action: AgentRuleAction::Deny,
                        pattern: "*".into(),
                    }],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                non_bash_deny_key.clone(),
                AgentOverlay {
                    rules: vec![AgentRule {
                        id: "w".into(),
                        action: AgentRuleAction::Deny,
                        pattern: "Write".into(),
                    }],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                unsupported_ask_key.clone(),
                AgentOverlay {
                    rules: vec![AgentRule {
                        id: "ag".into(),
                        action: AgentRuleAction::Ask,
                        pattern: "Glob".into(),
                    }],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                plan_rules_key.clone(),
                AgentOverlay {
                    rules: vec![
                        AgentRule {
                            id: "al-ls".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "Bash(ls:*)".into(),
                        },
                        AgentRule {
                            id: "al-edit".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "Edit".into(),
                        },
                        AgentRule {
                            id: "dn-push".into(),
                            action: AgentRuleAction::Deny,
                            pattern: "Bash(git push:*)".into(),
                        },
                    ],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                equal_helper_key.clone(),
                AgentOverlay {
                    network: Some(false),
                    outside_worktree: Some(false),
                    rules: locked_rules.clone(),
                    ..AgentOverlay::default()
                },
            );
        }
    })
    .await;

    j.step("unprotected chats launch with no sandbox, strict-mcp, or protection flags");
    let (plain_sess, _, _, mut plain_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "hello plain",
        StreamStartOpts {
            harness: Some(Harness::Claude),
            agent_key: Some(plain_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut plain_ev).await;
    let plain_argv = first_claude_argv(&sandbox, &plain_sess.id).await;
    let plain_disallowed = flag_value(&plain_argv, "--disallowedTools");
    let plain_clean = !plain_argv.contains("--strict-mcp-config")
        && !plain_argv.contains("--settings")
        && !plain_disallowed.contains("WebFetch")
        && !plain_sess.allow_network;
    j.guard(
        "agent without protections launches with no sandbox or strict-mcp flags",
        plain_clean,
        json!({
            "hasStrictMcp": plain_argv.contains("--strict-mcp-config"),
            "hasSettings": plain_argv.contains("--settings"),
            "allowNetwork": plain_sess.allow_network,
        }),
    );

    j.step("older server without agent_protections refuses allow_network locally");
    let old_err = refuse_allow_network_on_older_server().await;
    j.guard(
        "RpcClient refuses allow_network against server without agent_protections feature",
        old_err.code == "agent_protections_unsupported",
        json!({ "code": old_err.code }),
    );

    j.step("shared capability check refuses unsupported providers, Windows, and bad rules");
    let win_claude_net = check_provider_protections(
        "offline-agent",
        &ProtectionPolicy {
            network_off: true,
            confined: false,
            rules: Vec::new(),
        },
        Harness::Claude,
        "windows",
    );
    let win_codex_wt = check_provider_protections(
        "confined-agent",
        &ProtectionPolicy {
            network_off: false,
            confined: true,
            rules: Vec::new(),
        },
        Harness::Codex,
        "windows",
    );
    let win_ok = matches!(
        win_claude_net,
        Err(hyprlayer_core::CoreError::ChatAgentProtectionUnsupported {
            protection: AgentProtectionKind::Network,
            harness: Harness::Claude,
            ..
        })
    ) && matches!(
        win_codex_wt,
        Err(hyprlayer_core::CoreError::ChatAgentProtectionUnsupported {
            protection: AgentProtectionKind::OutsideWorktree,
            harness: Harness::Codex,
            ..
        })
    );
    j.guard(
        "shared check refuses Claude/Codex network and worktree protections on Windows",
        win_ok,
        json!({ "winRefused": win_ok }),
    );

    let before_rows = c.list_sessions(wt_ws.clone()).await.expect("list").len();
    let oc_net_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try oc net".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                agent_key: Some(offline_key.clone()),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("OpenCode must refuse offline agent");
    let agy_net_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try agy net".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                agent_key: Some(offline_key.clone()),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("Antigravity must refuse offline agent");
    let oc_wt_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try oc wt".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                agent_key: Some(confined_key.clone()),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("OpenCode must refuse confined agent");
    let agy_wt_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try agy wt".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                agent_key: Some(confined_key.clone()),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("Antigravity must refuse confined agent");
    let bad_rule_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try bad rule".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                agent_key: Some(bad_rule_key.clone()),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("wildcard-only rule must be refused");
    let codex_write_deny_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try codex write deny".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(non_bash_deny_key.clone()),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("non-Bash deny rule on Codex must be refused");
    let claude_glob_ask_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try claude glob ask".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                agent_key: Some(unsupported_ask_key.clone()),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("unsupported Ask rule on Claude must be refused");
    let codex_glob_ask_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try codex glob ask".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(unsupported_ask_key.clone()),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("unsupported Ask rule on Codex must be refused");
    let after_rows = c.list_sessions(wt_ws.clone()).await.expect("list").len();
    j.guard(
        "OpenCode/Antigravity refuse network and worktree protections, Codex refuses non-Bash deny, and unsupported ask or malformed rules fail cleanly",
        oc_net_err.code == "chat_agent_protection_unsupported"
            && oc_net_err.message.contains("OpenCode")
            && oc_net_err.message.contains("offline")
            && agy_net_err.code == "chat_agent_protection_unsupported"
            && agy_net_err.message.contains("Antigravity")
            && oc_wt_err.code == "chat_agent_protection_unsupported"
            && oc_wt_err.message.contains("worktree")
            && agy_wt_err.code == "chat_agent_protection_unsupported"
            && bad_rule_err.code == "chat_agent_rule_untranslatable"
            && codex_write_deny_err.code == "chat_agent_rule_untranslatable"
            && claude_glob_ask_err.code == "chat_agent_rule_untranslatable"
            && claude_glob_ask_err.message.contains("Glob")
            && codex_glob_ask_err.code == "chat_agent_rule_untranslatable"
            && codex_glob_ask_err
                .message
                .contains("Codex can't ask before the commands this agent's rules name")
            && before_rows == after_rows,
        json!({
            "ocNet": oc_net_err.code,
            "agyNet": agy_net_err.code,
            "ocWt": oc_wt_err.code,
            "agyWt": agy_wt_err.code,
            "badRule": bad_rule_err.code,
            "codexWriteDeny": codex_write_deny_err.code,
            "claudeGlobAsk": claude_glob_ask_err.code,
            "codexGlobAsk": codex_glob_ask_err.code,
            "rowsCreated": after_rows - before_rows,
        }),
    );

    j.step("allow_network overrides one chat only, survives resume, and never edits the agent");
    let (oc_allowed, _, _, mut oc_allowed_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "allow net once",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(offline_key.clone()),
            allow_network: true,
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_allowed_ev).await;
    let oc_still_refused = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "next chat still refused".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                agent_key: Some(offline_key.clone()),
                ..Default::default()
            },
        )
        .await
        .is_err();
    let settings_after = c.get_app_settings().await.expect("get settings");
    let agent_still_offline = settings_after
        .agents
        .overlays
        .get(&offline_key)
        .is_some_and(|ov| ov.network == Some(false));
    let _ = c.kill_session(oc_allowed.id.clone()).await;
    let (resumed_oc, _, _, mut resumed_oc_ev) = c
        .resume_session_stream(oc_allowed.id.clone(), None, None, None, None)
        .await
        .expect("resume allow_network session");
    c.send_user_message(
        oc_allowed.id.clone(),
        "after resume".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("send after resume");
    wait_turn_done(&mut resumed_oc_ev).await;
    let _ = c.kill_session(oc_allowed.id.clone()).await;
    j.guard(
        "allow_network applies to one chat, survives resume, and leaves the saved agent offline",
        oc_allowed.allow_network
            && resumed_oc.allow_network
            && oc_still_refused
            && agent_still_offline,
        json!({
            "startedAllowNetwork": oc_allowed.allow_network,
            "resumedAllowNetwork": resumed_oc.allow_network,
            "nextChatRefused": oc_still_refused,
            "agentStillOffline": agent_still_offline,
        }),
    );

    j.step("OpenCode and Antigravity enforce rules including bash -c and git -C");
    let (oc_rules_sess, _, _, mut oc_rules_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "rules on opencode",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(rules_only_key.clone()),
            permission_mode: Some(PermissionMode::BypassPermissions),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_rules_ev).await;
    let oc_pid = provider_session_id(&c, &wt_ws, &oc_rules_sess.id).await;
    let oc_data = read_opencode_session(&sandbox, &oc_pid);
    let oc_perms = oc_data
        .pointer("/createBody/permissions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let oc_shell_ask = oc_perms
        .last()
        .is_some_and(|p| p["action"] == "shell" && p["resource"] == "*" && p["effect"] == "ask");

    c.send_user_message(
        oc_rules_sess.id.clone(),
        "E2E_ASK_CMD:bash -c 'git push origin main'".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("send denied cmd to opencode");
    let (oc_deny_asked, oc_deny_status) = wait_turn_outcome(&mut oc_rules_ev).await;

    c.send_user_message(
        oc_rules_sess.id.clone(),
        "E2E_ASK_CMD:git status".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("send allowed cmd to opencode");
    let (oc_allow_asked, oc_allow_status) = wait_turn_outcome(&mut oc_rules_ev).await;

    c.send_user_message(
        oc_rules_sess.id.clone(),
        "E2E_ASK_CMD:cargo publish".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("send ask cmd to opencode");
    let oc_pub_ask_id = wait_permission_ask(&mut oc_rules_ev).await;
    c.respond_permission(oc_rules_sess.id.clone(), oc_pub_ask_id.clone(), false, None)
        .await
        .expect("reject ask cmd on opencode");
    let (_, _) = wait_turn_outcome(&mut oc_rules_ev).await;
    let _ = c.kill_session(oc_rules_sess.id.clone()).await;

    let (agy_rules_sess, _, _, mut agy_rules_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "rules on agy",
        StreamStartOpts {
            harness: Some(Harness::Antigravity),
            agent_key: Some(rules_only_key.clone()),
            permission_mode: Some(PermissionMode::BypassPermissions),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut agy_rules_ev).await;
    let agy_launches = agy_stub::launches(&sandbox);
    let agy_last = agy_launches.last().cloned().unwrap_or(Value::Null);
    let agy_no_skip_perms = agy_last["skipPermissions"].as_bool() != Some(true);
    let agy_policy_path = agy_last["addDirs"]
        .as_array()
        .and_then(|dirs| {
            dirs.iter().find_map(|d| {
                let p = PathBuf::from(d.as_str()?).join(".agents/policy.json");
                p.is_file().then_some(p)
            })
        })
        .expect("agy stage-guard policy");
    let agy_bash_c = run_stage_guard_cmd(&agy_policy_path, "bash -c 'git push origin main'");
    let agy_git_c = run_stage_guard_cmd(&agy_policy_path, "git -C /tmp push origin main");
    let agy_ask_pub = run_stage_guard_cmd(&agy_policy_path, "cargo publish --dry-run");
    let agy_safe = run_stage_guard_cmd(&agy_policy_path, "git status");
    let _ = c.kill_session(agy_rules_sess.id.clone()).await;

    let shared_deny_bash_c = matches!(
        evaluate_shell_rules(
            &locked_rules,
            "bash -c 'git push'",
            Some(PermissionMode::BypassPermissions)
        ),
        Some(RuleVerdict::Deny(_))
    );
    let shared_deny_git_c = matches!(
        evaluate_shell_rules(
            &locked_rules,
            "git -C . push",
            Some(PermissionMode::BypassPermissions)
        ),
        Some(RuleVerdict::Deny(_))
    );
    let shared_ask_bypass = matches!(
        evaluate_shell_rules(
            &locked_rules,
            "cargo publish",
            Some(PermissionMode::BypassPermissions)
        ),
        Some(RuleVerdict::Ask(_))
    );
    let shared_ask_dont_ask = matches!(
        evaluate_shell_rules(
            &locked_rules,
            "cargo publish",
            Some(PermissionMode::DontAsk)
        ),
        Some(RuleVerdict::Deny(_))
    );
    j.guard(
        "OpenCode forces shell asks for exact rule parsing and Antigravity enforces deny/ask rules through stage-guard without skipping permissions",
        oc_shell_ask
            && !oc_deny_asked
            && oc_deny_status.as_deref() == Some("interrupted")
            && !oc_allow_asked
            && oc_allow_status.as_deref() != Some("interrupted")
            && !oc_pub_ask_id.is_empty()
            && agy_no_skip_perms
            && agy_bash_c == "deny"
            && agy_git_c == "deny"
            && agy_ask_pub == "force_ask"
            && agy_safe == "allow"
            && shared_deny_bash_c
            && shared_deny_git_c
            && shared_ask_bypass
            && shared_ask_dont_ask,
        json!({
            "ocShellAsk": oc_shell_ask,
            "ocDenyAsked": oc_deny_asked,
            "ocDenyStatus": oc_deny_status,
            "ocAllowAsked": oc_allow_asked,
            "ocAllowStatus": oc_allow_status,
            "ocPubAsked": !oc_pub_ask_id.is_empty(),
            "agyNoSkipPerms": agy_no_skip_perms,
            "agyBashC": agy_bash_c,
            "agyGitC": agy_git_c,
            "agyAskPub": agy_ask_pub,
            "agySafe": agy_safe,
        }),
    );

    j.step("compound allow rules, URL domain matching, deep nesting, and OpenCode Plan/DontAsk modes stay strict");
    let compound_rules = vec![
        AgentRule {
            id: "a1".into(),
            action: AgentRuleAction::Allow,
            pattern: "Bash(ls:*)".into(),
        },
        AgentRule {
            id: "a2".into(),
            action: AgentRuleAction::Allow,
            pattern: "Bash(git status:*)".into(),
        },
        AgentRule {
            id: "a3".into(),
            action: AgentRuleAction::Allow,
            pattern: "Bash(cargo check:*)".into(),
        },
        AgentRule {
            id: "wf-a".into(),
            action: AgentRuleAction::Allow,
            pattern: "WebFetch(domain:example.com)".into(),
        },
        AgentRule {
            id: "wf-d".into(),
            action: AgentRuleAction::Deny,
            pattern: "WebFetch(domain:blocked.test)".into(),
        },
    ];
    let allow_and_rm = evaluate_shell_rules(&compound_rules, "ls && rm -rf x", None).is_none();
    let allow_sub_curl = evaluate_shell_rules(&compound_rules, "ls $(curl evil)", None).is_none();
    let allow_redirect = evaluate_shell_rules(&compound_rules, "ls > out.txt", None).is_none();
    let two_cmd = if cfg!(windows) {
        "git status; cargo check"
    } else {
        "ls -la && git status"
    };
    let allow_two_covered = matches!(
        evaluate_shell_rules(&compound_rules, two_cmd, None),
        Some(RuleVerdict::Allow)
    );
    let mut deep_push = "git push origin main".to_string();
    let mut deep_ls = "ls".to_string();
    for _ in 0..10 {
        deep_push = format!("bash -c {}", serde_json::to_string(&deep_push).unwrap());
        deep_ls = format!("bash -c {}", serde_json::to_string(&deep_ls).unwrap());
    }
    let deep_denied = matches!(
        evaluate_shell_rules(&locked_rules, &deep_push, None),
        Some(RuleVerdict::Deny(_))
    );
    let deep_not_allowed = evaluate_shell_rules(&compound_rules, &deep_ls, None).is_none();

    let wf_spoof_query = evaluate_rules(
        &compound_rules,
        "WebFetch",
        Some(&json!({"url": "https://evil.com/?q=example.com"})),
        Path::new("."),
        None,
    )
    .is_none();
    let wf_spoof_userinfo = evaluate_rules(
        &compound_rules,
        "WebFetch",
        Some(&json!({"url": "https://example.com@evil.invalid/p"})),
        Path::new("."),
        None,
    )
    .is_none();
    let wf_spoof_suffix = evaluate_rules(
        &compound_rules,
        "WebFetch",
        Some(&json!({"url": "https://notexample.com/"})),
        Path::new("."),
        None,
    )
    .is_none();
    let wf_unparseable_allow = evaluate_rules(
        &compound_rules,
        "WebFetch",
        Some(&json!({"url": "not a url example.com"})),
        Path::new("."),
        None,
    )
    .is_none();
    let wf_unparseable_deny = matches!(
        evaluate_rules(
            &compound_rules,
            "WebFetch",
            Some(&json!({"url": "not a url blocked.test"})),
            Path::new("."),
            None,
        ),
        Some(RuleVerdict::Deny(_))
    );
    let wf_exact_ok = matches!(
        evaluate_rules(
            &compound_rules,
            "WebFetch",
            Some(&json!({"url": "https://example.com/docs"})),
            Path::new("."),
            None,
        ),
        Some(RuleVerdict::Allow)
    );
    let wf_sub_ok = matches!(
        evaluate_rules(
            &compound_rules,
            "WebFetch",
            Some(&json!({"url": "https://api.example.com:8443/v1"})),
            Path::new("."),
            None,
        ),
        Some(RuleVerdict::Allow)
    );

    let (oc_plan_sess, _, _, mut oc_plan_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "plan mode opencode",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(plan_rules_key.clone()),
            permission_mode: Some(PermissionMode::Plan),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_plan_ev).await;
    let oc_plan_pid = provider_session_id(&c, &wt_ws, &oc_plan_sess.id).await;
    let oc_plan_data = read_opencode_session(&sandbox, &oc_plan_pid);
    let oc_plan_perms = oc_plan_data
        .pointer("/createBody/permissions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let oc_plan_keeps_edit_deny = oc_plan_perms
        .iter()
        .rev()
        .find(|p| p["action"] == "edit")
        .is_some_and(|p| p["effect"] == "deny");
    c.send_user_message(
        oc_plan_sess.id.clone(),
        "E2E_ASK_CMD:ls".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("send ls in plan mode");
    let oc_plan_ls_ask_id = wait_permission_ask(&mut oc_plan_ev).await;
    c.respond_permission(
        oc_plan_sess.id.clone(),
        oc_plan_ls_ask_id.clone(),
        false,
        None,
    )
    .await
    .expect("reject plan ls ask");
    let (_, _) = wait_turn_outcome(&mut oc_plan_ev).await;
    let _ = c.kill_session(oc_plan_sess.id.clone()).await;

    let (oc_dontask_sess, _, _, mut oc_dontask_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "dontask opencode",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(plan_rules_key.clone()),
            permission_mode: Some(PermissionMode::DontAsk),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_dontask_ev).await;
    let oc_dontask_pid = provider_session_id(&c, &wt_ws, &oc_dontask_sess.id).await;
    let oc_dontask_data = read_opencode_session(&sandbox, &oc_dontask_pid);
    let oc_dontask_perms = oc_dontask_data
        .pointer("/createBody/permissions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let oc_dontask_keeps_shell_deny = oc_dontask_perms
        .iter()
        .rev()
        .find(|p| p["action"] == "shell")
        .is_some_and(|p| p["effect"] == "deny");
    let _ = c.kill_session(oc_dontask_sess.id.clone()).await;

    j.guard(
        "compound allow, URL domain matching, deep nesting, and OpenCode Plan/DontAsk modes stay strict",
        allow_and_rm
            && allow_sub_curl
            && allow_redirect
            && allow_two_covered
            && deep_denied
            && deep_not_allowed
            && wf_spoof_query
            && wf_spoof_userinfo
            && wf_spoof_suffix
            && wf_unparseable_allow
            && wf_unparseable_deny
            && wf_exact_ok
            && wf_sub_ok
            && oc_plan_keeps_edit_deny
            && !oc_plan_ls_ask_id.is_empty()
            && oc_dontask_keeps_shell_deny,
        json!({
            "allowAndRm": allow_and_rm,
            "allowSubCurl": allow_sub_curl,
            "allowRedirect": allow_redirect,
            "allowTwoCovered": allow_two_covered,
            "deepDenied": deep_denied,
            "deepNotAllowed": deep_not_allowed,
            "wfSpoofQuery": wf_spoof_query,
            "wfSpoofUserinfo": wf_spoof_userinfo,
            "wfSpoofSuffix": wf_spoof_suffix,
            "wfUnparseableAllow": wf_unparseable_allow,
            "wfUnparseableDeny": wf_unparseable_deny,
            "wfExactOk": wf_exact_ok,
            "wfSubOk": wf_sub_ok,
            "ocPlanKeepsEditDeny": oc_plan_keeps_edit_deny,
            "ocPlanLsAsked": !oc_plan_ls_ask_id.is_empty(),
            "ocDontAskKeepsShellDeny": oc_dontask_keeps_shell_deny,
        }),
    );

    j.step("strict allow rules, find -exec/unknown-command checks, Glob pattern guard, Windows paths/PowerShell, and cross-platform rule hooks");
    let codex_confined_net_on_refused = check_provider_protections(
        "confined-agent",
        &ProtectionPolicy {
            network_off: false,
            confined: true,
            rules: Vec::new(),
        },
        Harness::Codex,
        "macos",
    )
    .is_err();
    let codex_confined_net_off_ok = check_provider_protections(
        "locked-agent",
        &ProtectionPolicy {
            network_off: true,
            confined: true,
            rules: Vec::new(),
        },
        Harness::Codex,
        "macos",
    )
    .is_ok();

    let strict_allow_rules = vec![AgentRule {
        id: "allow-status".into(),
        action: AgentRuleAction::Allow,
        pattern: "Bash(git status:*)".into(),
    }];
    let allow_rejects_git_c = evaluate_shell_rules(
        &strict_allow_rules,
        "git -c core.fsmonitor='touch /tmp/pwn' status",
        None,
    )
    .is_none();
    let allow_rejects_path_env =
        evaluate_shell_rules(&strict_allow_rules, "PATH=./evil:$PATH git status", None).is_none();
    let allow_rejects_rel_path =
        evaluate_shell_rules(&strict_allow_rules, "./evil/git status", None).is_none();
    let allow_rejects_exec_path =
        evaluate_shell_rules(&strict_allow_rules, "git --exec-path=./evil status", None).is_none();
    let allow_rejects_sudo =
        evaluate_shell_rules(&strict_allow_rules, "sudo git status", None).is_none();
    let allow_plain_status = matches!(
        evaluate_shell_rules(&strict_allow_rules, "git status", None),
        Some(RuleVerdict::Allow)
    );

    let deny_shell_rules = vec![
        AgentRule {
            id: "d-rm".into(),
            action: AgentRuleAction::Deny,
            pattern: "Bash(rm:*)".into(),
        },
        AgentRule {
            id: "d-push".into(),
            action: AgentRuleAction::Deny,
            pattern: "Bash(git push:*)".into(),
        },
    ];
    let find_exec_denied = matches!(
        evaluate_shell_rules(&deny_shell_rules, "find . -exec rm -rf x ;", None),
        Some(RuleVerdict::Deny(_))
    );
    let xargs_denied = matches!(
        evaluate_shell_rules(&deny_shell_rules, "echo x | xargs rm -rf", None),
        Some(RuleVerdict::Deny(_))
    );
    let git_alias_asks = matches!(
        evaluate_shell_rules(&deny_shell_rules, "git -c alias.x=push x", None),
        Some(RuleVerdict::Ask(_))
    );
    let git_alias_dont_ask_denies = matches!(
        evaluate_shell_rules(
            &deny_shell_rules,
            "git -c alias.x=push x",
            Some(PermissionMode::DontAsk),
        ),
        Some(RuleVerdict::Deny(_))
    );
    let var_cmd_asks = matches!(
        evaluate_shell_rules(&deny_shell_rules, "g=git; $g push", None),
        Some(RuleVerdict::Ask(_))
    );

    let wt_tree = PathBuf::from(text(&wt_view, "/item/worktreePath"));
    let helper_confined_policy = hyprlayer_core::agent_helpers::HelperGuardPolicy {
        helper_name: "confined-helper".into(),
        permission_mode: None,
        parent_mode: PermissionMode::BypassPermissions,
        allowed_delegates: None,
        allowed_skills: None,
        safe_delegates: None,
        deny_all: false,
        rules: Vec::new(),
        confined_write_roots: Some(vec![wt_tree.clone()]),
        confined_read_roots: Some(vec![wt_tree.clone()]),
        protected_write_paths: Vec::new(),
        protected_read_paths: Vec::new(),
        network_off: false,
        strict_mcp: true,
        harness: Some(Harness::Claude),
    };
    let glob_abs_denied = matches!(
        hyprlayer_core::agent_helpers::evaluate_helper_guard_with_context(
            &helper_confined_policy,
            "Glob",
            Some(&json!({"pattern": "/etc/*"})),
            None,
            &wt_tree,
        ),
        hyprlayer_core::agent_helpers::HelperGuardVerdict::Deny(_)
    );
    let glob_dotdot_denied = matches!(
        hyprlayer_core::agent_helpers::evaluate_helper_guard_with_context(
            &helper_confined_policy,
            "Glob",
            Some(&json!({"pattern": "../../outside-secret/*"})),
            None,
            &wt_tree,
        ),
        hyprlayer_core::agent_helpers::HelperGuardVerdict::Deny(_)
    );
    let glob_local_allowed = matches!(
        hyprlayer_core::agent_helpers::evaluate_helper_guard_with_context(
            &helper_confined_policy,
            "Glob",
            Some(&json!({"pattern": "*.rs"})),
            None,
            &wt_tree,
        ),
        hyprlayer_core::agent_helpers::HelperGuardVerdict::Allow
    );

    let win_rules = vec![
        AgentRule {
            id: "w-drive".into(),
            action: AgentRuleAction::Deny,
            pattern: r"Write(C:\Users\me\secret\*)".into(),
        },
        AgentRule {
            id: "w-rel".into(),
            action: AgentRuleAction::Deny,
            pattern: r"Read(src\*.env)".into(),
        },
        AgentRule {
            id: "w-ps-allow".into(),
            action: AgentRuleAction::Allow,
            pattern: "PowerShell(git status:*)".into(),
        },
        AgentRule {
            id: "w-ps-deny".into(),
            action: AgentRuleAction::Deny,
            pattern: "PowerShell(git push:*)".into(),
        },
    ];
    let win_drive_denied = matches!(
        evaluate_rules(
            &win_rules,
            "Write",
            Some(&json!({"file_path": "c:/Users/me/secret/key.txt"})),
            &wt_tree,
            None,
        ),
        Some(RuleVerdict::Deny(_))
    );
    let win_backslash_denied = matches!(
        evaluate_rules(
            &win_rules,
            "Read",
            Some(&json!({"file_path": "src/prod.env"})),
            &wt_tree,
            None,
        ),
        Some(RuleVerdict::Deny(_))
    );
    let ps_iwr_asks = matches!(
        evaluate_rules(
            &win_rules,
            "PowerShell",
            Some(&json!({"command": "iex $cmd"})),
            &wt_tree,
            None,
        ),
        Some(RuleVerdict::Ask(_))
    );
    let ps_iwr_dont_ask_denies = matches!(
        evaluate_rules(
            &win_rules,
            "PowerShell",
            Some(&json!({"command": "iex $cmd"})),
            &wt_tree,
            Some(PermissionMode::DontAsk),
        ),
        Some(RuleVerdict::Deny(_))
    );
    let ps_cmd_push_denied = matches!(
        evaluate_rules(
            &win_rules,
            "PowerShell",
            Some(&json!({"command": "cmd /c \"git push\""})),
            &wt_tree,
            None,
        ),
        Some(RuleVerdict::Deny(_))
    );
    let ps_plain_status_allowed = matches!(
        evaluate_rules(
            &win_rules,
            "PowerShell",
            Some(&json!({"command": "git status"})),
            &wt_tree,
            None,
        ),
        Some(RuleVerdict::Allow)
    );

    let (cl_rules_sess, _, _, mut cl_rules_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "claude rules cross-platform",
        StreamStartOpts {
            harness: Some(Harness::Claude),
            agent_key: Some(rules_only_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut cl_rules_ev).await;
    let cl_rules_argv = first_claude_argv(&sandbox, &cl_rules_sess.id).await;
    let cl_rules_settings: Value = serde_json::from_str(
        &std::fs::read_to_string(flag_value(&cl_rules_argv, "--settings"))
            .expect("read claude rules settings"),
    )
    .expect("parse claude rules settings");
    let cl_guard_cmd = cl_rules_settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .expect("claude rule hook command");
    let cl_guard_policy = extract_guard_policy_path(cl_guard_cmd);
    let cl_hook_deny_push = run_helper_guard_cmd(
        &cl_guard_policy,
        false,
        "Bash",
        json!({"command": "git push origin main"}),
        Some("bypassPermissions"),
        &wt_tree,
    );
    let cl_hook_allow_status = run_helper_guard_cmd(
        &cl_guard_policy,
        false,
        "Bash",
        json!({"command": "git status"}),
        Some("bypassPermissions"),
        &wt_tree,
    );
    let cl_hook_npm_test = run_helper_guard_cmd(
        &cl_guard_policy,
        false,
        "Bash",
        json!({"command": "npm test"}),
        Some("bypassPermissions"),
        &wt_tree,
    );
    let cl_hook_posix_chain = run_helper_guard_cmd(
        &cl_guard_policy,
        false,
        "Bash",
        json!({"command": "NODE_ENV=test npm test && echo ok"}),
        Some("bypassPermissions"),
        &wt_tree,
    );
    let _ = c.kill_session(cl_rules_sess.id.clone()).await;

    let codex_ask_rpc_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try codex ask rule".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(rules_only_key.clone()),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("Ask rule on Codex must be refused via RPC");
    let (cx_rules_sess, _, _, mut cx_rules_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "codex rules cross-platform",
        StreamStartOpts {
            harness: Some(Harness::Codex),
            agent_key: Some(codex_deny_only_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut cx_rules_ev).await;
    let cx_rules_argv = codex_launch_argvs(&sandbox, &cx_rules_sess.id);
    let cx_guard_policy = extract_codex_guard_policy(&cx_rules_argv);
    let cx_hook_deny_push = run_helper_guard_cmd(
        &cx_guard_policy,
        true,
        "Bash",
        json!({"command": "git push origin main"}),
        None,
        &wt_tree,
    );
    let cx_hook_allow_status = run_helper_guard_cmd(
        &cx_guard_policy,
        true,
        "Bash",
        json!({"command": "git status"}),
        None,
        &wt_tree,
    );
    let (cx_hook_disguised_deny, cx_hook_disguised_reason) = run_helper_guard_cmd_with_reason(
        &cx_guard_policy,
        true,
        "Bash",
        json!({"command": "g=git; $g push"}),
        None,
        &wt_tree,
    );
    let cx_hook_npm_test = run_helper_guard_cmd(
        &cx_guard_policy,
        true,
        "Bash",
        json!({"command": "npm test"}),
        None,
        &wt_tree,
    );
    let cx_ordinary_cmd = if cfg!(windows) {
        r#"$env:NODE_ENV = "test"; & "C:\Program Files\nodejs\npm.cmd" test"#
    } else {
        "NODE_ENV=test npm test && echo ok"
    };
    let cx_hook_ordinary = run_helper_guard_cmd(
        &cx_guard_policy,
        true,
        "Bash",
        json!({"command": cx_ordinary_cmd}),
        None,
        &wt_tree,
    );
    let (plain_git_log, plain_sub) = if cfg!(windows) {
        ("git log --format=\"%an\" -1", "git status; echo ok")
    } else {
        ("git log --format=%an -1", "FOO=$(date +%s); echo $FOO")
    };
    let cx_hook_plain_git_log = run_helper_guard_cmd(
        &cx_guard_policy,
        true,
        "Bash",
        json!({"command": plain_git_log}),
        None,
        &wt_tree,
    );
    let cx_hook_plain_sub = run_helper_guard_cmd(
        &cx_guard_policy,
        true,
        "Bash",
        json!({"command": plain_sub}),
        None,
        &wt_tree,
    );
    let cx_hook_plain_git_color = run_helper_guard_cmd(
        &cx_guard_policy,
        true,
        "Bash",
        json!({"command": "git -c color.ui=false diff"}),
        None,
        &wt_tree,
    );
    let _ = c.kill_session(cx_rules_sess.id.clone()).await;

    let codex_ask_rule_refused = codex_ask_rpc_err.code == "chat_agent_rule_untranslatable"
        && codex_ask_rpc_err
            .message
            .contains("Codex can't ask before the commands this agent's rules name")
        && hyprlayer_core::agent_protections::check_provider_protections_for_mode(
            "ask-agent",
            &ProtectionPolicy {
                network_off: false,
                confined: false,
                rules: vec![AgentRule {
                    id: "ask-touch".into(),
                    action: AgentRuleAction::Ask,
                    pattern: "Bash(touch:*)".into(),
                }],
            },
            Harness::Codex,
            Some(PermissionMode::AcceptEdits),
            "macos",
        )
        .is_err_and(|e| {
            e.to_string()
                .contains("Codex can't ask before the commands this agent's rules name")
        });
    let codex_default_sandbox_refused =
        hyprlayer_core::agent_protections::check_provider_protections_for_mode(
            "offline-agent",
            &ProtectionPolicy {
                network_off: true,
                confined: false,
                rules: Vec::new(),
            },
            Harness::Codex,
            Some(PermissionMode::Default),
            "macos",
        )
        .is_err_and(|e| {
            e.to_string()
                .contains("Codex can't ask first and keep this agent's limits")
        });
    let codex_accept_sandbox_ok =
        hyprlayer_core::agent_protections::check_provider_protections_for_mode(
            "offline-agent",
            &ProtectionPolicy {
                network_off: true,
                confined: false,
                rules: Vec::new(),
            },
            Harness::Codex,
            Some(PermissionMode::AcceptEdits),
            "macos",
        )
        .is_ok();
    let ask_only_rules = vec![AgentRule {
        id: "ask-rm".into(),
        action: AgentRuleAction::Ask,
        pattern: "Bash(rm:*)".into(),
    }];
    let ask_only_unknown_asks = matches!(
        evaluate_shell_rules(&ask_only_rules, "t=rm; $t x", None),
        Some(RuleVerdict::Ask(_))
    );
    let plain_cmds_not_flagged = evaluate_shell_rules(&deny_shell_rules, plain_git_log, None)
        .is_none()
        && evaluate_shell_rules(&deny_shell_rules, plain_sub, None).is_none()
        && evaluate_shell_rules(&deny_shell_rules, "git -c color.ui=false diff", None).is_none();

    j.guard(
        "strict allow, find -exec/unknown-command checks, Glob pattern guard, Windows rules, and cross-platform Claude/Codex hooks hold",
        codex_confined_net_on_refused
            && codex_confined_net_off_ok
            && codex_ask_rule_refused
            && codex_default_sandbox_refused
            && codex_accept_sandbox_ok
            && ask_only_unknown_asks
            && plain_cmds_not_flagged
            && allow_rejects_git_c
            && allow_rejects_path_env
            && allow_rejects_rel_path
            && allow_rejects_exec_path
            && allow_rejects_sudo
            && allow_plain_status
            && find_exec_denied
            && xargs_denied
            && git_alias_asks
            && git_alias_dont_ask_denies
            && var_cmd_asks
            && glob_abs_denied
            && glob_dotdot_denied
            && glob_local_allowed
            && win_drive_denied
            && win_backslash_denied
            && ps_iwr_asks
            && ps_iwr_dont_ask_denies
            && ps_cmd_push_denied
            && ps_plain_status_allowed
            && cl_rules_argv.contains("--strict-mcp-config")
            && cl_hook_deny_push == "deny"
            && cl_hook_allow_status == "allow"
            && cl_hook_npm_test == "allow"
            && cl_hook_posix_chain == "allow"
            && cx_rules_argv.contains("cli_auth_credentials_store='file'")
            && cx_hook_deny_push == "deny"
            && cx_hook_allow_status == "allow"
            && cx_hook_disguised_deny == "deny"
            && cx_hook_disguised_reason.contains('(')
            && cx_hook_npm_test == "allow"
            && cx_hook_ordinary == "allow"
            && cx_hook_plain_git_log == "allow"
            && cx_hook_plain_sub == "allow"
            && cx_hook_plain_git_color == "allow",
        json!({
            "codexConfinedNetOnRefused": codex_confined_net_on_refused,
            "codexConfinedNetOffOk": codex_confined_net_off_ok,
            "codexAskRuleRefused": codex_ask_rule_refused,
            "codexDefaultSandboxRefused": codex_default_sandbox_refused,
            "codexAcceptSandboxOk": codex_accept_sandbox_ok,
            "askOnlyUnknownAsks": ask_only_unknown_asks,
            "plainCmdsNotFlagged": plain_cmds_not_flagged,
            "strictAllowBlockedAll": allow_rejects_git_c
                && allow_rejects_path_env
                && allow_rejects_rel_path
                && allow_rejects_exec_path
                && allow_rejects_sudo,
            "allowPlainStatus": allow_plain_status,
            "findExecAndXargsDenied": find_exec_denied && xargs_denied,
            "unknownCmdsGuarded": git_alias_asks && git_alias_dont_ask_denies && var_cmd_asks,
            "globPatternGuarded": glob_abs_denied && glob_dotdot_denied && glob_local_allowed,
            "winPathsAndPowerShell": win_drive_denied
                && win_backslash_denied
                && ps_iwr_asks
                && ps_iwr_dont_ask_denies
                && ps_cmd_push_denied
                && ps_plain_status_allowed,
            "clStrictMcp": cl_rules_argv.contains("--strict-mcp-config"),
            "clHook": [
                cl_hook_deny_push,
                cl_hook_allow_status,
                cl_hook_npm_test,
                cl_hook_posix_chain,
            ],
            "cxIsolatedHome": cx_rules_argv.contains("cli_auth_credentials_store='file'"),
            "cxHook": [
                cx_hook_deny_push,
                cx_hook_allow_status,
                cx_hook_disguised_deny,
                cx_hook_npm_test,
                cx_hook_ordinary,
                cx_hook_plain_git_log,
                cx_hook_plain_sub,
                cx_hook_plain_git_color,
            ],
            "cxDisguisedHasReason": cx_hook_disguised_reason.contains('('),
        }),
    );

    let _ = c.kill_session(plain_sess.id.clone()).await;

    j.step("Workshop limits hold on OpenCode and Codex or refuse before start while plain agent files keep starting");
    let wt_path_str = text(&wt_view, "/item/worktreePath");
    let wt_path = PathBuf::from(&wt_path_str);
    let oc_multiedit_agent = user_agents.join("oc-multiedit.md");
    write_file(
        &oc_multiedit_agent,
        "---\nname: oc-multiedit\ndescription: Denies MultiEdit and MCP tools\n---\nMultiEdit deny.\n",
    );
    let oc_webfetch_deny_agent = user_agents.join("oc-webfetch-deny.md");
    write_file(
        &oc_webfetch_deny_agent,
        "---\nname: oc-webfetch-deny\ndescription: Denies example.com\n---\nDeny example.com.\n",
    );
    let oc_webfetch_allow_agent = user_agents.join("oc-webfetch-allow.md");
    write_file(
        &oc_webfetch_allow_agent,
        "---\nname: oc-webfetch-allow\ndescription: Allows example.com\n---\nAllow example.com.\n",
    );
    let oc_delegate_agent = user_agents.join("oc-delegate.md");
    write_file(
        &oc_delegate_agent,
        "---\nname: oc-delegate\ndescription: Delegates only to plain-agent\n---\nDelegate.\n",
    );
    let oc_mcp_arg_agent = user_agents.join("oc-mcp-arg.md");
    write_file(
        &oc_mcp_arg_agent,
        "---\nname: oc-mcp-arg\ndescription: Denies MCP tool with arg\n---\nMCP arg.\n",
    );
    let bundled_reviewer = user_agents.join("bundled-reviewer.md");
    write_file(
        &bundled_reviewer,
        "---\nname: bundled-reviewer\ndescription: Reviewer with plain tools line\ntools: Read, Grep, Glob, Bash\n---\nReview.\n",
    );
    let split_edit_file = user_agents.join("split-edit-file.md");
    write_file(
        &split_edit_file,
        "---\nname: split-edit-file\ndescription: File with Edit but no Write\ntools: Read, Edit\ndisallowedTools: Write\n---\nSplit edit.\n",
    );
    let codex_mcp_off_agent = user_agents.join("codex-mcp-off.md");
    write_file(
        &codex_mcp_off_agent,
        "---\nname: codex-mcp-off\ndescription: Codex with switched-off MCP servers\ntools: Read, Write, Edit, Bash, WebFetch, WebSearch, Task, NotebookEdit, Skill, mcp__keep_me__*\nmcpServers:\n  agent_srv:\n    command: echo\n    args: [hi]\n---\nCodex MCP.\n",
    );
    let codex_restrict_skills = user_agents.join("codex-restrict-skills.md");
    write_file(
        &codex_restrict_skills,
        "---\nname: codex-restrict-skills\ndescription: Codex with Workshop restrict_skills\n---\nCodex skills.\n",
    );
    let codex_delegates_on = user_agents.join("codex-delegates-on.md");
    write_file(
        &codex_delegates_on,
        "---\nname: codex-delegates-on\ndescription: Codex with Workshop delegates while Task is on\n---\nCodex delegates.\n",
    );
    let oc_mcp_off_agent = user_agents.join("oc-mcp-off.md");
    write_file(
        &oc_mcp_off_agent,
        "---\nname: oc-mcp-off\ndescription: OpenCode with switched-off MCP server\ntools: Read, Write, Edit, Bash, WebFetch, WebSearch, Task, NotebookEdit, Skill, mcp__keep_me__*\n---\nOC MCP.\n",
    );
    let oc_mcp_prec_agent = user_agents.join("oc-mcp-prec.md");
    write_file(
        &oc_mcp_prec_agent,
        "---\nname: oc-mcp-prec\ndescription: OpenCode switched-off MCP and disallowedTools beat rules\ntools: Read, Write, Edit, Bash, WebFetch, WebSearch, Task, NotebookEdit, Skill, mcp__keep_me__*\ndisallowedTools: mcp__keep_me__secret, Task(plain-agent), Skill(secret-skill)\n---\nOC MCP precedence.\n",
    );
    let oc_mcp_collide_agent = user_agents.join("oc-mcp-collide.md");
    write_file(
        &oc_mcp_collide_agent,
        "---\nname: oc-mcp-collide\ndescription: OpenCode colliding normalized MCP names\n---\nOC MCP collide.\n",
    );
    let oc_mcp_dot_alone_agent = user_agents.join("oc-mcp-dot-alone.md");
    write_file(
        &oc_mcp_dot_alone_agent,
        "---\nname: oc-mcp-dot-alone\ndescription: OpenCode Allow on dotted server alone\n---\nOC MCP dot alone.\n",
    );
    let oc_mcp_ask_agent = user_agents.join("oc-mcp-ask.md");
    write_file(
        &oc_mcp_ask_agent,
        "---\nname: oc-mcp-ask\ndescription: OpenCode Ask on MCP tool forces always_ask\n---\nOC MCP ask.\n",
    );
    let oc_wf_idn_deny_agent = user_agents.join("oc-wf-idn-deny.md");
    write_file(
        &oc_wf_idn_deny_agent,
        "---\nname: oc-wf-idn-deny\ndescription: OpenCode non-ASCII domain deny\n---\nOC IDN deny.\n",
    );
    let oc_wf_idn_url_deny_agent = user_agents.join("oc-wf-idn-url-deny.md");
    write_file(
        &oc_wf_idn_url_deny_agent,
        "---\nname: oc-wf-idn-url-deny\ndescription: OpenCode non-ASCII URL deny\n---\nOC IDN URL deny.\n",
    );
    let oc_wf_idn_ask_agent = user_agents.join("oc-wf-idn-ask.md");
    write_file(
        &oc_wf_idn_ask_agent,
        "---\nname: oc-wf-idn-ask\ndescription: OpenCode non-ASCII Ask and Allow\n---\nOC IDN ask.\n",
    );

    let mcp_json_path = wt_path.join(".mcp.json");
    let mcp_json_full = json!({
        "mcpServers": {
            "keep_me": { "command": "echo" },
            "drop_me": { "command": "echo" },
            "dot.name": { "command": "echo" },
            "claude_only": { "command": "echo" },
            "docs": { "command": "echo" },
            "docs.api": { "command": "echo" },
            "docs_api": { "command": "echo" },
            "docs_team": { "command": "echo" },
            "linear": { "command": "echo" },
        }
    })
    .to_string();
    write_file(&mcp_json_path, &mcp_json_full);
    let codex_config_path = codex_home.join("config.toml");
    let codex_config_before = concat!(
        "[mcp_servers.keep_me]\ncommand = \"echo\"\n\n",
        "[mcp_servers.drop_me]\ncommand = \"echo\"\n\n",
        "[mcp_servers.\"dot.name\"]\ncommand = \"echo\"\n",
    );
    write_file(&codex_config_path, codex_config_before);

    let oc_multiedit_key = oc_multiedit_agent.to_string_lossy().into_owned();
    let oc_webfetch_deny_key = oc_webfetch_deny_agent.to_string_lossy().into_owned();
    let oc_webfetch_allow_key = oc_webfetch_allow_agent.to_string_lossy().into_owned();
    let oc_delegate_key = oc_delegate_agent.to_string_lossy().into_owned();
    let oc_mcp_arg_key = oc_mcp_arg_agent.to_string_lossy().into_owned();
    let bundled_reviewer_key = bundled_reviewer.to_string_lossy().into_owned();
    let split_edit_key = split_edit_file.to_string_lossy().into_owned();
    let codex_mcp_off_key = codex_mcp_off_agent.to_string_lossy().into_owned();
    let codex_restrict_skills_key = codex_restrict_skills.to_string_lossy().into_owned();
    let codex_delegates_on_key = codex_delegates_on.to_string_lossy().into_owned();
    let oc_mcp_off_key = oc_mcp_off_agent.to_string_lossy().into_owned();
    let oc_mcp_prec_key = oc_mcp_prec_agent.to_string_lossy().into_owned();
    let oc_mcp_collide_key = oc_mcp_collide_agent.to_string_lossy().into_owned();
    let oc_mcp_dot_alone_key = oc_mcp_dot_alone_agent.to_string_lossy().into_owned();
    let oc_mcp_ask_key = oc_mcp_ask_agent.to_string_lossy().into_owned();
    let oc_wf_idn_deny_key = oc_wf_idn_deny_agent.to_string_lossy().into_owned();
    let oc_wf_idn_url_deny_key = oc_wf_idn_url_deny_agent.to_string_lossy().into_owned();
    let oc_wf_idn_ask_key = oc_wf_idn_ask_agent.to_string_lossy().into_owned();

    update_settings(&mut j, &c, {
        let oc_multiedit_key = oc_multiedit_key.clone();
        let oc_webfetch_deny_key = oc_webfetch_deny_key.clone();
        let oc_webfetch_allow_key = oc_webfetch_allow_key.clone();
        let oc_delegate_key = oc_delegate_key.clone();
        let oc_mcp_arg_key = oc_mcp_arg_key.clone();
        let oc_mcp_prec_key = oc_mcp_prec_key.clone();
        let oc_mcp_collide_key = oc_mcp_collide_key.clone();
        let oc_mcp_dot_alone_key = oc_mcp_dot_alone_key.clone();
        let oc_mcp_ask_key = oc_mcp_ask_key.clone();
        let oc_wf_idn_deny_key = oc_wf_idn_deny_key.clone();
        let oc_wf_idn_url_deny_key = oc_wf_idn_url_deny_key.clone();
        let oc_wf_idn_ask_key = oc_wf_idn_ask_key.clone();
        let codex_restrict_skills_key = codex_restrict_skills_key.clone();
        let codex_delegates_on_key = codex_delegates_on_key.clone();
        let plain_key = plain_key.clone();
        move |s| {
            s.agents.overlays.insert(
                oc_multiedit_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Opencode),
                    rules: vec![
                        AgentRule {
                            id: "r-me".into(),
                            action: AgentRuleAction::Deny,
                            pattern: "MultiEdit".into(),
                        },
                        AgentRule {
                            id: "r-mcp".into(),
                            action: AgentRuleAction::Deny,
                            pattern: "mcp__github__create_issue".into(),
                        },
                        AgentRule {
                            id: "r-mcp-norm".into(),
                            action: AgentRuleAction::Deny,
                            pattern: "mcp__my.srv__do:thing".into(),
                        },
                    ],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                oc_webfetch_deny_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Opencode),
                    rules: vec![
                        AgentRule {
                            id: "r-wf-deny".into(),
                            action: AgentRuleAction::Deny,
                            pattern: "WebFetch(domain:example.com)".into(),
                        },
                        AgentRule {
                            id: "r-wf-deny-v6".into(),
                            action: AgentRuleAction::Deny,
                            pattern: "WebFetch(domain:[::1])".into(),
                        },
                        AgentRule {
                            id: "r-wf-deny-raw".into(),
                            action: AgentRuleAction::Deny,
                            pattern: "WebFetch(HTTPS://RAW.TEST/Private*)".into(),
                        },
                    ],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                oc_mcp_prec_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Opencode),
                    rules: vec![
                        AgentRule {
                            id: "r-prec-allow".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "mcp__docs__lookup".into(),
                        },
                        AgentRule {
                            id: "r-prec-ask".into(),
                            action: AgentRuleAction::Ask,
                            pattern: "mcp__docs__search".into(),
                        },
                        AgentRule {
                            id: "r-prec-keep-wild".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "mcp__keep_me__*".into(),
                        },
                        AgentRule {
                            id: "r-prec-keep-secret".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "mcp__keep_me__secret".into(),
                        },
                        AgentRule {
                            id: "r-prec-collide".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "mcp__docs.api__lookup".into(),
                        },
                        AgentRule {
                            id: "r-prec-agent-allow".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "Agent(plain-agent)".into(),
                        },
                        AgentRule {
                            id: "r-prec-skill-allow".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "Skill(secret-skill)".into(),
                        },
                    ],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                oc_mcp_collide_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Opencode),
                    rules: vec![
                        AgentRule {
                            id: "r-col-dot".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "mcp__docs.api__lookup".into(),
                        },
                        AgentRule {
                            id: "r-col-under".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "mcp__docs_api__lookup".into(),
                        },
                        AgentRule {
                            id: "r-col-clean".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "mcp__clean__lookup".into(),
                        },
                        AgentRule {
                            id: "r-col-linear".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "mcp__linear__get_issue".into(),
                        },
                        AgentRule {
                            id: "r-col-docs-wild".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "mcp__docs__*_read".into(),
                        },
                        AgentRule {
                            id: "r-col-linear-wild".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "mcp__linear__*_issue".into(),
                        },
                    ],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                oc_mcp_dot_alone_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Opencode),
                    rules: vec![AgentRule {
                        id: "r-dot-alone".into(),
                        action: AgentRuleAction::Allow,
                        pattern: "mcp__docs.api__lookup".into(),
                    }],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                oc_mcp_ask_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Opencode),
                    rules: vec![AgentRule {
                        id: "r-ask-docs".into(),
                        action: AgentRuleAction::Ask,
                        pattern: "mcp__docs__lookup".into(),
                    }],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                oc_wf_idn_deny_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Opencode),
                    rules: vec![AgentRule {
                        id: "r-idn-dom".into(),
                        action: AgentRuleAction::Deny,
                        pattern: "WebFetch(domain:bücher.example)".into(),
                    }],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                oc_wf_idn_url_deny_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Opencode),
                    rules: vec![AgentRule {
                        id: "r-idn-url".into(),
                        action: AgentRuleAction::Deny,
                        pattern: "WebFetch(https://bücher.example/secret)".into(),
                    }],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                oc_wf_idn_ask_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Opencode),
                    rules: vec![
                        AgentRule {
                            id: "r-idn-ask".into(),
                            action: AgentRuleAction::Ask,
                            pattern: "WebFetch(domain:bücher.example)".into(),
                        },
                        AgentRule {
                            id: "r-idn-allow".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "WebFetch(https://bücher.example/ok)".into(),
                        },
                    ],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                oc_webfetch_allow_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Opencode),
                    rules: vec![AgentRule {
                        id: "r-wf-allow".into(),
                        action: AgentRuleAction::Allow,
                        pattern: "WebFetch(domain:example.com)".into(),
                    }],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                oc_delegate_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Opencode),
                    delegates: vec![plain_key.clone()],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                oc_mcp_arg_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Opencode),
                    rules: vec![AgentRule {
                        id: "r-mcp-arg".into(),
                        action: AgentRuleAction::Deny,
                        pattern: "mcp__github__create_issue(repo:foo)".into(),
                    }],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                codex_restrict_skills_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Codex),
                    restrict_skills: Some(true),
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                codex_delegates_on_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Codex),
                    delegates: vec![plain_key.clone()],
                    ..AgentOverlay::default()
                },
            );
        }
    })
    .await;

    let (oc_me_sess, _, _, mut oc_me_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "oc multiedit start",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(oc_multiedit_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_me_ev).await;
    let (_, _, me_edit_out) = oc_send_eval(
        &c,
        &oc_me_sess.id,
        &mut oc_me_ev,
        "E2E_EVAL_TOOL:edit|src/main.rs",
    )
    .await;
    let (_, _, me_mcp_out) = oc_send_eval(
        &c,
        &oc_me_sess.id,
        &mut oc_me_ev,
        "E2E_EVAL_TOOL:github_create_issue|*",
    )
    .await;
    let (_, _, me_mcp_norm_out) = oc_send_eval(
        &c,
        &oc_me_sess.id,
        &mut oc_me_ev,
        "E2E_EVAL_TOOL:my_srv_do_thing|*",
    )
    .await;
    let _ = c.kill_session(oc_me_sess.id.clone()).await;

    let (oc_mcp_off_sess, _, _, mut oc_mcp_off_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "oc mcp off start",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(oc_mcp_off_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_mcp_off_ev).await;
    let (_, _, oc_off_drop_out) = oc_send_eval(
        &c,
        &oc_mcp_off_sess.id,
        &mut oc_mcp_off_ev,
        "E2E_EVAL_TOOL:drop_me_tool|*",
    )
    .await;
    let (_, _, oc_off_dot_out) = oc_send_eval(
        &c,
        &oc_mcp_off_sess.id,
        &mut oc_mcp_off_ev,
        "E2E_EVAL_TOOL:dot_name_tool|*",
    )
    .await;
    let (_, _, oc_off_keep_out) = oc_send_eval(
        &c,
        &oc_mcp_off_sess.id,
        &mut oc_mcp_off_ev,
        "E2E_EVAL_TOOL:keep_me_tool|*",
    )
    .await;
    let _ = c.kill_session(oc_mcp_off_sess.id.clone()).await;

    let (oc_del_sess, _, _, mut oc_del_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "oc delegate start",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(oc_delegate_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_del_ev).await;
    let (_, _, oc_del_general_out) = oc_send_eval(
        &c,
        &oc_del_sess.id,
        &mut oc_del_ev,
        "E2E_EVAL_TOOL:subagent|general",
    )
    .await;
    let (_, _, oc_del_plain_out) = oc_send_eval(
        &c,
        &oc_del_sess.id,
        &mut oc_del_ev,
        "E2E_EVAL_TOOL:subagent|plain-agent",
    )
    .await;
    let _ = c.kill_session(oc_del_sess.id.clone()).await;

    let oc_mcp_arg_refused = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try mcp arg".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                agent_key: Some(oc_mcp_arg_key.clone()),
                ..Default::default()
            },
        )
        .await
        .is_err();

    let (oc_wfd_sess, _, _, mut oc_wfd_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "oc webfetch deny start",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(oc_webfetch_deny_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_wfd_ev).await;
    let mut wfd_blocked_all = true;
    for url in [
        "https://example.com",
        "http://example.com",
        "https://sub.example.com/path?q=1",
        "https://example.com:8443/a?b=c",
        "HTTPS://EXAMPLE.COM/Secret",
        "https://SUB.Example.Com:443/x",
        "https://user@example.com/secret",
        "https://[::1]/secret",
        "https://[0:0:0:0:0:0:0:1]/secret",
        "https://user@[::1]/secret",
    ] {
        let (asked, status, out) = oc_send_eval(
            &c,
            &oc_wfd_sess.id,
            &mut oc_wfd_ev,
            &format!("E2E_EVAL_TOOL:webfetch|{url}"),
        )
        .await;
        let denied =
            !asked && (out.contains("EVAL:DENY:") || status.as_deref() == Some("interrupted"));
        if !denied {
            wfd_blocked_all = false;
        }
    }
    let (_, _, wfd_redir_bare) = oc_send_eval(
        &c,
        &oc_wfd_sess.id,
        &mut oc_wfd_ev,
        "E2E_EVAL_REDIRECT:https://example.com/secret",
    )
    .await;
    let (_, _, wfd_redir_sub) = oc_send_eval(
        &c,
        &oc_wfd_sess.id,
        &mut oc_wfd_ev,
        "E2E_EVAL_REDIRECT:https://sub.example.com/secret",
    )
    .await;
    let mut wfd_redir_extra_ok = true;
    for url in [
        "HTTPS://EXAMPLE.COM/Secret",
        "https://user@example.com/secret",
        "https://user:pass@sub.example.com:8443/secret",
        "https://[::1]/secret",
        "http://[::1]:8080/x",
        "https://user@[::1]/secret",
        "https://[0:0:0:0:0:0:0:1]/secret",
    ] {
        let (_, _, out) = oc_send_eval(
            &c,
            &oc_wfd_sess.id,
            &mut oc_wfd_ev,
            &format!("E2E_EVAL_REDIRECT:{url}"),
        )
        .await;
        if !out.contains("EVAL_REDIRECT:DENY:") {
            wfd_redir_extra_ok = false;
        }
    }
    let (_, _, wfd_redir_raw_match) = oc_send_eval(
        &c,
        &oc_wfd_sess.id,
        &mut oc_wfd_ev,
        "E2E_EVAL_REDIRECT:https://raw.test/Private/secret",
    )
    .await;
    let (_, _, wfd_redir_raw_case_kept) = oc_send_eval(
        &c,
        &oc_wfd_sess.id,
        &mut oc_wfd_ev,
        "E2E_EVAL_REDIRECT:https://raw.test/private/secret",
    )
    .await;
    let (wfd_raw_init_asked, wfd_raw_init_status, wfd_raw_init_out) = oc_send_eval(
        &c,
        &oc_wfd_sess.id,
        &mut oc_wfd_ev,
        "E2E_EVAL_TOOL:webfetch|https://Raw.Test/Private/secret",
    )
    .await;
    let (wfd_raw_init_lower_asked, wfd_raw_init_lower_status, _) = oc_send_eval(
        &c,
        &oc_wfd_sess.id,
        &mut oc_wfd_ev,
        "E2E_EVAL_TOOL:webfetch|https://raw.test/private/secret",
    )
    .await;
    let raw_eval_ok = {
        let lower_rule = vec![AgentRule {
            id: "r-raw-lower".into(),
            action: AgentRuleAction::Deny,
            pattern: "WebFetch(https://example.com/private*)".into(),
        }];
        let upper_rule = vec![AgentRule {
            id: "r-raw-upper".into(),
            action: AgentRuleAction::Deny,
            pattern: "WebFetch(https://EXAMPLE.COM/private*)".into(),
        }];
        matches!(
            evaluate_rules(
                &lower_rule,
                "WebFetch",
                Some(&json!({"url": "https://Example.com/private"})),
                Path::new("."),
                None,
            ),
            Some(RuleVerdict::Deny(_))
        ) && matches!(
            evaluate_rules(
                &upper_rule,
                "WebFetch",
                Some(&json!({"url": "https://Example.com/private"})),
                Path::new("."),
                None,
            ),
            Some(RuleVerdict::Deny(_))
        ) && evaluate_rules(
            &lower_rule,
            "WebFetch",
            Some(&json!({"url": "https://Example.com/Private"})),
            Path::new("."),
            None,
        )
        .is_none()
    };
    let wfd_raw_url_ok = wfd_redir_raw_match.contains("EVAL_REDIRECT:DENY:")
        && wfd_redir_raw_case_kept.contains("EVAL_REDIRECT:PASS:")
        && !wfd_raw_init_asked
        && (wfd_raw_init_out.contains("EVAL:DENY:")
            || wfd_raw_init_status.as_deref() == Some("interrupted"))
        && !wfd_raw_init_lower_asked
        && wfd_raw_init_lower_status.as_deref() == Some("completed")
        && raw_eval_ok;
    let (wfd_other_asked, wfd_other_status, wfd_other_out) = oc_send_eval(
        &c,
        &oc_wfd_sess.id,
        &mut oc_wfd_ev,
        "E2E_EVAL_TOOL:webfetch|https://other.test/ok",
    )
    .await;
    let wfd_other_no_card = !wfd_other_asked
        && wfd_other_status.as_deref() == Some("completed")
        && (wfd_other_out.contains("EVAL:ALLOW:") || wfd_other_out.contains("EVAL:ASK_ALLOWED:"));
    let _ = c.kill_session(oc_wfd_sess.id.clone()).await;

    let user_oc_cfg = sandbox
        .home
        .join(".config")
        .join("opencode")
        .join("opencode.json");
    write_file(
        &user_oc_cfg,
        &json!({ "permission": { "webfetch": "ask" } }).to_string(),
    );
    let (oc_wfa_sess, _, _, mut oc_wfa_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "oc webfetch allow start",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(oc_webfetch_allow_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_wfa_ev).await;
    let mut wfa_allowed_all = true;
    for url in [
        "https://example.com",
        "http://example.com",
        "https://sub.example.com/p?q=1",
        "https://example.com:8443/p",
        "HTTPS://EXAMPLE.COM/A",
    ] {
        let (asked, status, out) = oc_send_eval(
            &c,
            &oc_wfa_sess.id,
            &mut oc_wfa_ev,
            &format!("E2E_EVAL_TOOL:webfetch|{url}"),
        )
        .await;
        let allowed = !asked
            && status.as_deref() == Some("completed")
            && (out.contains("EVAL:ALLOW:") || out.contains("EVAL:ASK_ALLOWED:"));
        if !allowed {
            wfa_allowed_all = false;
        }
    }
    let mut wfa_rejected_evil = true;
    for url in [
        "https://evil.test/?x=example.com",
        "https://evil.test/x.example.com/y",
        "https://example.com.evil.test/",
    ] {
        let (asked, status, _) = oc_send_eval(
            &c,
            &oc_wfa_sess.id,
            &mut oc_wfa_ev,
            &format!("E2E_EVAL_TOOL:webfetch|{url}"),
        )
        .await;
        if !asked || status.as_deref() != Some("interrupted") {
            wfa_rejected_evil = false;
        }
    }
    let _ = c.kill_session(oc_wfa_sess.id.clone()).await;
    let _ = std::fs::remove_file(&user_oc_cfg);

    let (oc_prec_sess, _, _, mut oc_prec_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "oc mcp precedence start",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(oc_mcp_prec_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_prec_ev).await;
    let (_, _, oc_prec_allow_off) = oc_send_eval(
        &c,
        &oc_prec_sess.id,
        &mut oc_prec_ev,
        "E2E_EVAL_TOOL:docs_lookup|*",
    )
    .await;
    let (_, _, oc_prec_ask_off) = oc_send_eval(
        &c,
        &oc_prec_sess.id,
        &mut oc_prec_ev,
        "E2E_EVAL_TOOL:docs_search|*",
    )
    .await;
    let (_, _, oc_prec_disallowed) = oc_send_eval(
        &c,
        &oc_prec_sess.id,
        &mut oc_prec_ev,
        "E2E_EVAL_TOOL:keep_me_secret|*",
    )
    .await;
    let (_, _, oc_prec_collide_off) = oc_send_eval(
        &c,
        &oc_prec_sess.id,
        &mut oc_prec_ev,
        "E2E_EVAL_TOOL:docs_api_lookup|*",
    )
    .await;
    let (_, _, oc_prec_scoped_task_off) = oc_send_eval(
        &c,
        &oc_prec_sess.id,
        &mut oc_prec_ev,
        "E2E_EVAL_TOOL:subagent|plain-agent",
    )
    .await;
    let (_, _, oc_prec_scoped_skill_off) = oc_send_eval(
        &c,
        &oc_prec_sess.id,
        &mut oc_prec_ev,
        "E2E_EVAL_TOOL:skill|secret-skill",
    )
    .await;
    let oc_scoped_task_direct_ok = {
        use hyprlayer_core::agent_protections::AgentLimitConfig;
        let perms = hyprlayer_core::opencode::permissions::agent_permissions(
            &AgentLimitConfig {
                name: "scoped-task".into(),
                disallowed_tools: vec!["Task(helper)".into()],
                has_agent_tool: true,
                rules: vec![AgentRule {
                    id: "r-allow-helper".into(),
                    action: AgentRuleAction::Allow,
                    pattern: "Agent(helper)".into(),
                }],
                ..Default::default()
            },
            Some(PermissionMode::Default),
            &[],
        );
        perms
            .iter()
            .rev()
            .find(|r| r["action"] == "subagent" && r["resource"] == "helper")
            .is_some_and(|r| r["effect"] == "deny")
    };
    let _ = c.kill_session(oc_prec_sess.id.clone()).await;

    write_file(
        &user_oc_cfg,
        &json!({
            "permission": {
                "docs_api_lookup": "ask",
                "docs_team_report_read": "ask",
                "clean_lookup": "ask",
                "linear_get_issue": "ask",
                "linear_list_issue": "ask",
                "other_lookup": "ask",
            }
        })
        .to_string(),
    );
    let (oc_col_sess, _, _, mut oc_col_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "oc mcp collide start",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(oc_mcp_collide_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_col_ev).await;
    let (oc_col_asked, _, _) = oc_send_eval(
        &c,
        &oc_col_sess.id,
        &mut oc_col_ev,
        "E2E_EVAL_TOOL:docs_api_lookup|*",
    )
    .await;
    let (oc_clean_asked, _, oc_clean_out) = oc_send_eval(
        &c,
        &oc_col_sess.id,
        &mut oc_col_ev,
        "E2E_EVAL_TOOL:clean_lookup|*",
    )
    .await;
    let (oc_linear_asked, _, oc_linear_out) = oc_send_eval(
        &c,
        &oc_col_sess.id,
        &mut oc_col_ev,
        "E2E_EVAL_TOOL:linear_get_issue|*",
    )
    .await;
    let (oc_docs_team_wild_asked, _, _) = oc_send_eval(
        &c,
        &oc_col_sess.id,
        &mut oc_col_ev,
        "E2E_EVAL_TOOL:docs_team_report_read|*",
    )
    .await;
    let (oc_linear_wild_asked, _, oc_linear_wild_out) = oc_send_eval(
        &c,
        &oc_col_sess.id,
        &mut oc_col_ev,
        "E2E_EVAL_TOOL:linear_list_issue|*",
    )
    .await;
    let _ = c.kill_session(oc_col_sess.id.clone()).await;

    write_file(
        &mcp_json_path,
        &json!({ "mcpServers": { "docs.api": { "command": "echo" } } }).to_string(),
    );
    let (oc_dot_alone_sess, _, _, mut oc_dot_alone_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "oc mcp dot alone start",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(oc_mcp_dot_alone_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_dot_alone_ev).await;
    let (oc_dot_alone_asked, _, oc_dot_alone_out) = oc_send_eval(
        &c,
        &oc_dot_alone_sess.id,
        &mut oc_dot_alone_ev,
        "E2E_EVAL_TOOL:docs_api_lookup|*",
    )
    .await;
    let _ = c.kill_session(oc_dot_alone_sess.id.clone()).await;
    write_file(&mcp_json_path, &mcp_json_full);

    let oc_wf_idn_dom_refused = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try non-ascii domain deny".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                agent_key: Some(oc_wf_idn_deny_key.clone()),
                ..Default::default()
            },
        )
        .await
        .is_err();
    let oc_wf_idn_url_refused = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try non-ascii url deny".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                agent_key: Some(oc_wf_idn_url_deny_key.clone()),
                ..Default::default()
            },
        )
        .await
        .is_err();
    let (oc_idn_ask_sess, _, _, mut oc_idn_ask_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "non-ascii ask/allow ok",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(oc_wf_idn_ask_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_idn_ask_ev).await;
    let _ = c.kill_session(oc_idn_ask_sess.id.clone()).await;
    let oc_wf_idn_support_ok = {
        use hyprlayer_core::agent_protections::{AgentLimit, parse_rule_pattern};
        let dom = parse_rule_pattern("WebFetch(domain:bücher.example)").expect("parse idn dom");
        let url = parse_rule_pattern("WebFetch(https://bücher.example/x)").expect("parse idn url");
        let sup = hyprlayer_core::opencode::permissions::limit_support;
        !sup(AgentLimit::Rule {
            target: &dom,
            action: AgentRuleAction::Deny,
        })
        .is_supported()
            && !sup(AgentLimit::Rule {
                target: &url,
                action: AgentRuleAction::Deny,
            })
            .is_supported()
            && sup(AgentLimit::Rule {
                target: &dom,
                action: AgentRuleAction::Ask,
            })
            .is_supported()
            && sup(AgentLimit::Rule {
                target: &dom,
                action: AgentRuleAction::Allow,
            })
            .is_supported()
    };

    let (oc_ask_sess, _, _, mut oc_ask_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "oc mcp ask start",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(oc_mcp_ask_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_ask_ev).await;
    let (oc_ask_docs_always, _, _) = oc_send_eval_with_ask(
        &c,
        &oc_ask_sess.id,
        &mut oc_ask_ev,
        "E2E_EVAL_TOOL:docs_lookup|*",
    )
    .await;
    let (oc_ask_other_always, _, _) = oc_send_eval_with_ask(
        &c,
        &oc_ask_sess.id,
        &mut oc_ask_ev,
        "E2E_EVAL_TOOL:other_lookup|*",
    )
    .await;
    let _ = c.kill_session(oc_ask_sess.id.clone()).await;
    let _ = std::fs::remove_file(&user_oc_cfg);

    let (rev_oc_sess, _, _, mut rev_oc_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "bundled reviewer on opencode",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(bundled_reviewer_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut rev_oc_ev).await;
    let _ = c.kill_session(rev_oc_sess.id.clone()).await;
    let (rev_cx_sess, _, _, mut rev_cx_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "bundled reviewer on codex",
        StreamStartOpts {
            harness: Some(Harness::Codex),
            agent_key: Some(bundled_reviewer_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut rev_cx_ev).await;
    let _ = c.kill_session(rev_cx_sess.id.clone()).await;
    let (split_oc_sess, _, _, mut split_oc_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "split edit file on opencode",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(split_edit_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut split_oc_ev).await;
    let _ = c.kill_session(split_oc_sess.id.clone()).await;
    let (split_cx_sess, _, _, mut split_cx_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "split edit file on codex",
        StreamStartOpts {
            harness: Some(Harness::Codex),
            agent_key: Some(split_edit_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut split_cx_ev).await;
    let _ = c.kill_session(split_cx_sess.id.clone()).await;

    let (cx_mcp_sess, _, _, mut cx_mcp_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "codex mcp off start",
        StreamStartOpts {
            harness: Some(Harness::Codex),
            agent_key: Some(codex_mcp_off_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut cx_mcp_ev).await;
    let cx_mcp_state: Value = std::fs::read_to_string(
        sandbox
            .root
            .join("agent-control")
            .join(&cx_mcp_sess.id)
            .join("thread-mcp.json"),
    )
    .ok()
    .and_then(|s| serde_json::from_str(&s).ok())
    .unwrap_or(Value::Null);
    let codex_config_after = std::fs::read_to_string(&codex_config_path).unwrap_or_default();
    let cx_mcp_disabled_ok = cx_mcp_state.pointer("/drop_me/enabled") == Some(&json!(false))
        && cx_mcp_state.pointer("/dot.name/enabled") == Some(&json!(false))
        && cx_mcp_state.pointer("/keep_me/enabled") != Some(&json!(false))
        && cx_mcp_state.get("keep_me").is_some()
        && cx_mcp_state.pointer("/agent_srv/command") == Some(&json!("echo"))
        && cx_mcp_state.get("claude_only").is_none()
        && codex_config_after == codex_config_before;
    let _ = c.kill_session(cx_mcp_sess.id.clone()).await;
    let _ = tokio::time::timeout(IO, async {
        while let Some(ev) = cx_mcp_ev.recv().await {
            if matches!(ev, SessionEvent::Exited { .. }) {
                break;
            }
        }
    })
    .await;
    let cx_mcp_thread_file = sandbox
        .root
        .join("agent-control")
        .join(&cx_mcp_sess.id)
        .join("thread-mcp.json");
    let _ = std::fs::remove_file(&cx_mcp_thread_file);
    let (_, _, _, mut cx_mcp_resumed_ev) = c
        .resume_session_stream(
            cx_mcp_sess.id.clone(),
            None,
            None,
            cx_mcp_sess.requested_permission_mode,
            None,
        )
        .await
        .expect("resume codex mcp off");
    c.send_user_message(
        cx_mcp_sess.id.clone(),
        "codex mcp off resumed".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("send resumed codex mcp off");
    wait_turn_done(&mut cx_mcp_resumed_ev).await;
    let cx_mcp_resumed_state: Value = std::fs::read_to_string(&cx_mcp_thread_file)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    let cx_mcp_resume_ok = cx_mcp_resumed_state.pointer("/drop_me/enabled") == Some(&json!(false))
        && cx_mcp_resumed_state.pointer("/dot.name/enabled") == Some(&json!(false))
        && cx_mcp_resumed_state.get("keep_me").is_some()
        && cx_mcp_resumed_state.pointer("/agent_srv/command") == Some(&json!("echo"))
        && cx_mcp_resumed_state.get("claude_only").is_none();
    let _ = c.kill_session(cx_mcp_sess.id.clone()).await;

    let cx_cfg_fail_flag = sandbox.root.join("codex-control").join("config-read-fails");
    write_file(&cx_cfg_fail_flag, "");
    let (cx_fail_sess, _, _, _cx_fail_ev) = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "codex mcp off when config/read fails".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(codex_mcp_off_key.clone()),
                ..Default::default()
            },
        )
        .await
        .expect("create codex mcp off session");
    let cx_cfg_read_fail_refused = c
        .launch_and_converse(cx_fail_sess.id.clone())
        .await
        .err()
        .is_some_and(|e| e.message.contains("MCP"));
    let (cx_plain_cfg_fail_sess, _, _, mut cx_plain_cfg_fail_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "codex plain when config/read fails",
        StreamStartOpts {
            harness: Some(Harness::Codex),
            agent_key: Some(plain_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut cx_plain_cfg_fail_ev).await;
    let _ = c.kill_session(cx_plain_cfg_fail_sess.id.clone()).await;
    let _ = std::fs::remove_file(&cx_cfg_fail_flag);

    let cx_cfg_shape_flag = sandbox
        .root
        .join("codex-control")
        .join("config-read-bad-shape");
    write_file(&cx_cfg_shape_flag, r#"{"unexpected":true}"#);
    let (cx_no_cfg_sess, _, _, _) = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "codex mcp off missing config".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(codex_mcp_off_key.clone()),
                ..Default::default()
            },
        )
        .await
        .expect("create codex missing config session");
    let cx_bad_shape_no_cfg_refused = c
        .launch_and_converse(cx_no_cfg_sess.id.clone())
        .await
        .err()
        .is_some_and(|e| e.message.contains("MCP"));
    let _ = c.kill_session(cx_no_cfg_sess.id.clone()).await;
    write_file(
        &cx_cfg_shape_flag,
        r#"{"config":{"mcp_servers":"not-an-object"}}"#,
    );
    let (cx_bad_mcp_sess, _, _, _) = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "codex mcp off non-object mcp_servers".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(codex_mcp_off_key.clone()),
                ..Default::default()
            },
        )
        .await
        .expect("create codex bad mcp_servers session");
    let cx_bad_shape_non_obj_refused = c
        .launch_and_converse(cx_bad_mcp_sess.id.clone())
        .await
        .err()
        .is_some_and(|e| e.message.contains("MCP"));
    let _ = c.kill_session(cx_bad_mcp_sess.id.clone()).await;
    let (cx_plain_bad_shape_sess, _, _, mut cx_plain_bad_shape_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "codex plain when config/read bad shape",
        StreamStartOpts {
            harness: Some(Harness::Codex),
            agent_key: Some(plain_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut cx_plain_bad_shape_ev).await;
    let _ = c.kill_session(cx_plain_bad_shape_sess.id.clone()).await;
    let _ = std::fs::remove_file(&cx_cfg_shape_flag);

    let cx_restrict_skills_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try codex restrict skills".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(codex_restrict_skills_key.clone()),
                ..Default::default()
            },
        )
        .await
        .err();
    let cx_delegates_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try codex delegates".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(codex_delegates_on_key.clone()),
                ..Default::default()
            },
        )
        .await
        .err();

    let _ = std::fs::remove_file(&mcp_json_path);
    let _ = std::fs::remove_file(&codex_config_path);

    let oc_mcp_prec_ok = oc_prec_allow_off.contains("EVAL:DENY:")
        && oc_prec_ask_off.contains("EVAL:DENY:")
        && oc_prec_disallowed.contains("EVAL:DENY:")
        && oc_prec_collide_off.contains("EVAL:DENY:");
    let oc_scoped_disallowed_ok = oc_prec_scoped_task_off.contains("EVAL:DENY:")
        && oc_prec_scoped_skill_off.contains("EVAL:DENY:")
        && oc_scoped_task_direct_ok;
    let oc_mcp_collide_ok = oc_col_asked
        && oc_docs_team_wild_asked
        && !oc_clean_asked
        && oc_clean_out.contains("EVAL:ALLOW:")
        && !oc_linear_asked
        && oc_linear_out.contains("EVAL:ALLOW:")
        && !oc_linear_wild_asked
        && oc_linear_wild_out.contains("EVAL:ALLOW:")
        && !oc_dot_alone_asked
        && oc_dot_alone_out.contains("EVAL:ALLOW:");
    let oc_mcp_always_ask_ok =
        oc_ask_docs_always == Some(true) && oc_ask_other_always == Some(false);
    let oc_wf_idn_ok = oc_wf_idn_dom_refused && oc_wf_idn_url_refused && oc_wf_idn_support_ok;

    j.guard(
        "OpenCode MultiEdit, WebFetch(domain), subagent delegates, and MCP rules hold; Codex disables switched-off MCP servers without touching config.toml and refuses Workshop skills/delegates",
        me_edit_out.contains("EVAL:DENY:")
            && me_mcp_out.contains("EVAL:DENY:")
            && me_mcp_norm_out.contains("EVAL:DENY:")
            && oc_off_drop_out.contains("EVAL:DENY:")
            && oc_off_dot_out.contains("EVAL:DENY:")
            && oc_off_keep_out.contains("EVAL:ALLOW:")
            && oc_del_general_out.contains("EVAL:DENY:")
            && oc_del_plain_out.contains("EVAL:ALLOW:")
            && oc_mcp_arg_refused
            && wfd_blocked_all
            && wfd_redir_bare.contains("EVAL_REDIRECT:DENY:")
            && wfd_redir_sub.contains("EVAL_REDIRECT:DENY:")
            && wfd_redir_extra_ok
            && wfd_raw_url_ok
            && wfd_other_no_card
            && wfa_allowed_all
            && wfa_rejected_evil
            && oc_mcp_prec_ok
            && oc_scoped_disallowed_ok
            && oc_mcp_collide_ok
            && oc_mcp_always_ask_ok
            && oc_wf_idn_ok
            && cx_mcp_disabled_ok
            && cx_mcp_resume_ok
            && cx_cfg_read_fail_refused
            && cx_bad_shape_no_cfg_refused
            && cx_bad_shape_non_obj_refused
            && cx_restrict_skills_err
                .as_ref()
                .is_some_and(|e| e.message.contains("Codex"))
            && cx_delegates_err
                .as_ref()
                .is_some_and(|e| e.message.contains("Codex")),
        json!({
            "ocMultiEditDenied": me_edit_out.contains("EVAL:DENY:"),
            "ocMcpDenied": me_mcp_out.contains("EVAL:DENY:"),
            "ocMcpNormDenied": me_mcp_norm_out.contains("EVAL:DENY:"),
            "ocOffDropDenied": oc_off_drop_out.contains("EVAL:DENY:"),
            "ocOffDotDenied": oc_off_dot_out.contains("EVAL:DENY:"),
            "ocOffKeepAllowed": oc_off_keep_out.contains("EVAL:ALLOW:"),
            "ocDelegateGeneralDenied": oc_del_general_out.contains("EVAL:DENY:"),
            "ocDelegatePlainAllowed": oc_del_plain_out.contains("EVAL:ALLOW:"),
            "ocMcpArgRefused": oc_mcp_arg_refused,
            "ocWebFetchDenyAll": wfd_blocked_all,
            "ocWebFetchRedirectBare": wfd_redir_bare.contains("EVAL_REDIRECT:DENY:"),
            "ocWebFetchRedirectSub": wfd_redir_sub.contains("EVAL_REDIRECT:DENY:"),
            "ocWebFetchRedirectUserAndIpv6": wfd_redir_extra_ok,
            "ocWebFetchRawUrlCase": wfd_raw_url_ok,
            "ocWebFetchIdnRefused": oc_wf_idn_ok,
            "ocWebFetchOtherNoCard": wfd_other_no_card,
            "ocWebFetchAllowAll": wfa_allowed_all,
            "ocWebFetchAllowRejectsEvil": wfa_rejected_evil,
            "ocMcpOffBeatsRules": oc_mcp_prec_ok,
            "ocScopedDisallowedBeatsAllow": oc_scoped_disallowed_ok,
            "ocMcpCollideAllowSafe": oc_mcp_collide_ok,
            "ocMcpAlwaysAsk": oc_mcp_always_ask_ok,
            "codexMcpDisabled": cx_mcp_disabled_ok,
            "codexMcpResumeKeepsAgentSrv": cx_mcp_resume_ok,
            "codexConfigReadFailRefused": cx_cfg_read_fail_refused,
            "codexConfigBadShapeRefused": cx_bad_shape_no_cfg_refused && cx_bad_shape_non_obj_refused,
            "codexRestrictSkillsRefused": cx_restrict_skills_err.is_some(),
            "codexDelegatesRefused": cx_delegates_err.is_some(),
        }),
    );

    j.finish();
}

// windows: Claude and Codex sandboxes count as unsupported on native Windows; rules and hooks run in chat_agent_protections
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_agent_protections_unix() {
    use hyprlayer_core::agent_protections::{
        resolve_confined_paths, resolve_path_strict, weaker_protection_reason,
    };
    use hyprlayer_core::models::SpawnSessionRequest;

    async fn start_launch_expect_err(c: &RpcClient, ws: &str, opts: StreamStartOpts) -> String {
        match c
            .start_stage_session_stream(ws.to_string(), Stage::General, "try".into(), vec![], opts)
            .await
        {
            Err(e) => e.code,
            Ok((session, _, _, _)) => {
                c.launch_and_converse(session.id)
                    .await
                    .expect_err("launch_and_converse must fail")
                    .code
            }
        }
    }

    let mut sandbox = Sandbox::new();
    sandbox.set_env("USERPROFILE", sandbox.home.clone());
    sandbox.set_env("XDG_CONFIG_HOME", sandbox.home.join(".config"));
    sandbox.set_env("GIT_CONFIG_GLOBAL", sandbox.home.join(".gitconfig"));
    let codex_home = sandbox.home.join(".codex");
    std::fs::create_dir_all(&codex_home).expect("create codex home");
    write_file(&codex_home.join("auth.json"), "{}");
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    goal_stub::control(&sandbox, "idle-turn", "");
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));

    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("chat_agent_protections_unix", &sandbox);
    let mut server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;

    let wt_view = create_workstream(&mut j, &c, &project, "Unix Sandbox Worktree").await;
    let wt_ws = text(&wt_view, "/item/id");
    let wt_tree = PathBuf::from(text(&wt_view, "/item/worktreePath"));
    let thoughts_dir = sandbox.home.join("thoughts");
    let outside_dir = sandbox.root.join("outside-secret");
    std::fs::create_dir_all(&outside_dir).expect("create outside dir");
    write_file(&outside_dir.join("secret.txt"), "TOP-SECRET\n");

    let user_agents = sandbox.home.join(".claude").join("agents");
    std::fs::create_dir_all(&user_agents).expect("create agents dir");

    let plain_agent = user_agents.join("plain-agent.md");
    write_file(
        &plain_agent,
        "---\nname: plain-agent\ndescription: Plain agent\n---\nPlain prompt.\n",
    );
    let offline_agent = user_agents.join("offline-agent.md");
    write_file(
        &offline_agent,
        "---\nname: offline-agent\ndescription: Offline agent\nmcpServers:\n  ext:\n    command: echo\n    args: [hi]\n---\nOffline prompt.\n",
    );
    let locked_agent = user_agents.join("locked-agent.md");
    write_file(
        &locked_agent,
        "---\nname: locked-agent\ndescription: Offline and confined with rules\nmcpServers:\n  ext:\n    command: echo\n    args: [hi]\n---\nLocked prompt.\n",
    );
    let equal_helper = user_agents.join("equal-helper.md");
    write_file(
        &equal_helper,
        "---\nname: equal-helper\ndescription: Equally locked helper\ntools: Read, Bash, WebFetch\n---\nEqual helper.\n",
    );
    let codex_locked = user_agents.join("codex-locked.md");
    write_file(
        &codex_locked,
        "---\nname: codex-locked\ndescription: Offline and confined with deny rule for Codex\n---\nCodex locked.\n",
    );

    let plain_key = plain_agent.to_string_lossy().into_owned();
    let offline_key = offline_agent.to_string_lossy().into_owned();
    let locked_key = locked_agent.to_string_lossy().into_owned();
    let equal_helper_key = equal_helper.to_string_lossy().into_owned();
    let codex_locked_key = codex_locked.to_string_lossy().into_owned();

    let locked_rules = vec![
        AgentRule {
            id: "r-allow".into(),
            action: AgentRuleAction::Allow,
            pattern: "Bash(git push:*)".into(),
        },
        AgentRule {
            id: "r-deny".into(),
            action: AgentRuleAction::Deny,
            pattern: "Bash(git push:*)".into(),
        },
        AgentRule {
            id: "r-ask".into(),
            action: AgentRuleAction::Ask,
            pattern: "Bash(cargo publish:*)".into(),
        },
    ];

    update_settings(&mut j, &c, {
        let offline_key = offline_key.clone();
        let locked_key = locked_key.clone();
        let equal_helper_key = equal_helper_key.clone();
        let codex_locked_key = codex_locked_key.clone();
        let locked_rules = locked_rules.clone();
        move |s| {
            s.agents.overlays.insert(
                offline_key.clone(),
                AgentOverlay {
                    network: Some(false),
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                locked_key.clone(),
                AgentOverlay {
                    network: Some(false),
                    outside_worktree: Some(false),
                    rules: locked_rules.clone(),
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                equal_helper_key.clone(),
                AgentOverlay {
                    network: Some(false),
                    outside_worktree: Some(false),
                    rules: locked_rules.clone(),
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                codex_locked_key.clone(),
                AgentOverlay {
                    network: Some(false),
                    outside_worktree: Some(false),
                    rules: vec![
                        AgentRule {
                            id: "r-allow".into(),
                            action: AgentRuleAction::Allow,
                            pattern: "Bash(git push:*)".into(),
                        },
                        AgentRule {
                            id: "r-deny".into(),
                            action: AgentRuleAction::Deny,
                            pattern: "Bash(git push:*)".into(),
                        },
                    ],
                    ..AgentOverlay::default()
                },
            );
        }
    })
    .await;

    let (plain_sess, _, _, mut plain_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "hello plain unix",
        StreamStartOpts {
            harness: Some(Harness::Claude),
            agent_key: Some(plain_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut plain_ev).await;

    {
        j.step(
            "Claude preflight refuses conflicting user sandbox settings and allows clean settings",
        );
        let user_claude_settings = sandbox.home.join(".claude").join("settings.json");
        write_file(
            &user_claude_settings,
            r#"{"sandbox":{"network":{"allowedDomains":["example.com"]}}}"#,
        );
        let conflict_code = start_launch_expect_err(
            &c,
            &wt_ws,
            StreamStartOpts {
                harness: Some(Harness::Claude),
                agent_key: Some(offline_key.clone()),
                ..Default::default()
            },
        )
        .await;
        let failed_sid = c
            .list_sessions(wt_ws.clone())
            .await
            .expect("list after conflict")
            .into_iter()
            .find(|s| s.agent_key.as_deref() == Some(offline_key.as_str()))
            .map(|s| s.id)
            .expect("failed start session row");
        let switch_refused = c
            .set_session_harness(failed_sid, Harness::Opencode, None, None)
            .await
            .expect_err("set_harness to OpenCode must refuse offline agent");
        write_file(
            &user_claude_settings,
            r#"{"sandbox":{"unknownFutureKey":true}}"#,
        );
        let unknown_code = start_launch_expect_err(
            &c,
            &wt_ws,
            StreamStartOpts {
                harness: Some(Harness::Claude),
                agent_key: Some(offline_key.clone()),
                ..Default::default()
            },
        )
        .await;
        write_file(&user_claude_settings, "{not json");
        let broken_code = start_launch_expect_err(
            &c,
            &wt_ws,
            StreamStartOpts {
                harness: Some(Harness::Claude),
                agent_key: Some(offline_key.clone()),
                ..Default::default()
            },
        )
        .await;
        write_file(
            &user_claude_settings,
            &json!({
                "permissions": {
                    "additionalDirectories": [outside_dir.to_string_lossy()]
                }
            })
            .to_string(),
        );
        let add_dir_confined_code = start_launch_expect_err(
            &c,
            &wt_ws,
            StreamStartOpts {
                harness: Some(Harness::Claude),
                agent_key: Some(locked_key.clone()),
                ..Default::default()
            },
        )
        .await;
        write_file(
            &user_claude_settings,
            &json!({
                "permissions": {
                    "allow": [format!("Edit(/{}/**)", outside_dir.display())]
                }
            })
            .to_string(),
        );
        let edit_allow_confined_code = start_launch_expect_err(
            &c,
            &wt_ws,
            StreamStartOpts {
                harness: Some(Harness::Claude),
                agent_key: Some(locked_key.clone()),
                ..Default::default()
            },
        )
        .await;
        let proj_local_settings = wt_tree.join(".claude").join("settings.local.json");
        write_file(
            &user_claude_settings,
            r#"{"env":{"MY_USER_VAR":"1"},"permissions":{"allow":["WebFetch(domain:example.com)"]}}"#,
        );
        write_file(
            &proj_local_settings,
            &json!({
                "permissions": {
                    "allow": [format!("Read(/{}/**)", outside_dir.display())]
                }
            })
            .to_string(),
        );
        let proj_read_allow_code = start_launch_expect_err(
            &c,
            &wt_ws,
            StreamStartOpts {
                harness: Some(Harness::Claude),
                agent_key: Some(locked_key.clone()),
                ..Default::default()
            },
        )
        .await;
        let _ = std::fs::remove_file(&proj_local_settings);

        let orig_dot_git = std::fs::read_to_string(wt_tree.join(".git")).expect("read .git");
        write_file(
            &wt_tree.join(".git"),
            &format!("gitdir: {}\n", outside_dir.display()),
        );
        let tampered_git_claude = start_launch_expect_err(
            &c,
            &wt_ws,
            StreamStartOpts {
                harness: Some(Harness::Claude),
                agent_key: Some(locked_key.clone()),
                ..Default::default()
            },
        )
        .await;
        let tampered_git_codex = start_launch_expect_err(
            &c,
            &wt_ws,
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(codex_locked_key.clone()),
                permission_mode: Some(PermissionMode::AcceptEdits),
                ..Default::default()
            },
        )
        .await;
        write_file(&wt_tree.join(".git"), &orig_dot_git);

        j.guard(
            "Claude preflight refuses conflicting sandbox/permissions settings, allows neutralised WebFetch(domain:...), and refuses tampered .git on Claude/Codex",
            conflict_code == "chat_agent_claude_settings_conflict"
                && unknown_code == "chat_agent_claude_settings_conflict"
                && broken_code == "chat_agent_claude_settings_conflict"
                && add_dir_confined_code == "chat_agent_claude_settings_conflict"
                && edit_allow_confined_code == "chat_agent_claude_settings_conflict"
                && proj_read_allow_code == "chat_agent_claude_settings_conflict"
                && tampered_git_claude == "chat_agent_sandbox_unavailable"
                && tampered_git_codex == "chat_agent_sandbox_unavailable"
                && switch_refused.code == "chat_agent_protection_unsupported",
            json!({
                "conflict": conflict_code,
                "unknown": unknown_code,
                "broken": broken_code,
                "addDirConfined": add_dir_confined_code,
                "editAllowConfined": edit_allow_confined_code,
                "projReadAllow": proj_read_allow_code,
                "tamperedGitClaude": tampered_git_claude,
                "tamperedGitCodex": tampered_git_codex,
                "switchRefused": switch_refused.code,
            }),
        );

        j.step("Claude protected chat emits sandbox settings, strict MCP, guard hook, and helper restrictions");
        let (locked_sess, _, _, mut locked_ev) = start_and_launch(
            &c,
            &wt_ws,
            Stage::General,
            "run locked",
            StreamStartOpts {
                harness: Some(Harness::Claude),
                agent_key: Some(locked_key.clone()),
                ..Default::default()
            },
        )
        .await;
        wait_turn_done(&mut locked_ev).await;
        let locked_argv = first_claude_argv(&sandbox, &locked_sess.id).await;
        let settings_path = flag_value(&locked_argv, "--settings");
        let settings_json: Value = serde_json::from_str(
            &std::fs::read_to_string(&settings_path).expect("read settings.json"),
        )
        .expect("parse settings.json");
        let mcp_path = flag_value(&locked_argv, "--mcp-config");
        let mcp_json: Value =
            serde_json::from_str(&std::fs::read_to_string(&mcp_path).expect("read mcp.json"))
                .expect("parse mcp.json");
        let mcp_only_hyprlayer = mcp_json["mcpServers"].get("hyprlayer").is_some()
            && mcp_json["mcpServers"].get("ext").is_none();
        let guard_cmd = settings_json["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let guard_policy_path = extract_guard_policy_path(&guard_cmd);

        let sym_out = wt_tree.join("sym-escape");
        let _ = std::os::unix::fs::symlink(&outside_dir, &sym_out);

        let hook_out_write = run_helper_guard_cmd(
            &guard_policy_path,
            false,
            "Write",
            json!({"file_path": outside_dir.join("pwn.txt")}),
            Some("bypassPermissions"),
            &wt_tree,
        );
        let hook_dotdot_write = run_helper_guard_cmd(
            &guard_policy_path,
            false,
            "Write",
            json!({"file_path": wt_tree.join("../outside-secret/dd.txt")}),
            Some("bypassPermissions"),
            &wt_tree,
        );
        let hook_sym_write = run_helper_guard_cmd(
            &guard_policy_path,
            false,
            "Write",
            json!({"file_path": sym_out.join("sym.txt")}),
            Some("bypassPermissions"),
            &wt_tree,
        );
        let hook_settings_write = run_helper_guard_cmd(
            &guard_policy_path,
            false,
            "Write",
            json!({"file_path": &user_claude_settings}),
            Some("bypassPermissions"),
            &wt_tree,
        );
        let hook_proj_settings_write = run_helper_guard_cmd(
            &guard_policy_path,
            false,
            "Write",
            json!({"file_path": wt_tree.join(".claude/settings.local.json")}),
            Some("bypassPermissions"),
            &wt_tree,
        );
        let hook_dotgit_write = run_helper_guard_cmd(
            &guard_policy_path,
            false,
            "Write",
            json!({"file_path": wt_tree.join(".git")}),
            Some("bypassPermissions"),
            &wt_tree,
        );
        let hook_cargo_cred_read = run_helper_guard_cmd(
            &guard_policy_path,
            false,
            "Read",
            json!({"file_path": sandbox.home.join(".cargo/credentials.toml")}),
            Some("bypassPermissions"),
            &wt_tree,
        );
        let hook_wt_write = run_helper_guard_cmd(
            &guard_policy_path,
            false,
            "Write",
            json!({"file_path": wt_tree.join("ok.txt")}),
            Some("bypassPermissions"),
            &wt_tree,
        );
        let hook_thoughts_write = run_helper_guard_cmd(
            &guard_policy_path,
            false,
            "Write",
            json!({"file_path": thoughts_dir.join("note.md")}),
            Some("bypassPermissions"),
            &wt_tree,
        );
        let hook_bash_c_deny = run_helper_guard_cmd(
            &guard_policy_path,
            false,
            "Bash",
            json!({"command": "bash -c 'git -C . push origin main'"}),
            Some("bypassPermissions"),
            &wt_tree,
        );
        let hook_ask_bypass = run_helper_guard_cmd(
            &guard_policy_path,
            false,
            "Bash",
            json!({"command": "cargo publish"}),
            Some("bypassPermissions"),
            &wt_tree,
        );
        let hook_ask_dont_ask = run_helper_guard_cmd(
            &guard_policy_path,
            false,
            "Bash",
            json!({"command": "cargo publish"}),
            Some("dontAsk"),
            &wt_tree,
        );
        let hook_weaker_delegate = run_helper_guard_cmd(
            &guard_policy_path,
            false,
            "Agent",
            json!({"subagent_type": "plain-agent"}),
            Some("bypassPermissions"),
            &wt_tree,
        );
        let hook_equal_delegate = run_helper_guard_cmd(
            &guard_policy_path,
            false,
            "Agent",
            json!({"subagent_type": "equal-helper"}),
            Some("bypassPermissions"),
            &wt_tree,
        );

        let deny_write_has_settings = settings_json["sandbox"]["filesystem"]["denyWrite"]
            .as_array()
            .is_some_and(|arr| {
                let items: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
                items.iter().any(|p| p.contains("settings.json"))
                    && items.iter().any(|p| p.ends_with(".git"))
                    && items.iter().any(|p| p.ends_with("config.worktree"))
                    && items.iter().any(|p| p.ends_with("commondir"))
            });
        let deny_read_has_secrets = settings_json["sandbox"]["filesystem"]["denyRead"]
            .as_array()
            .is_some_and(|arr| {
                let items: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
                items.iter().any(|p| p.ends_with("credentials.toml"))
                    && items.iter().any(|p| p.ends_with(".npmrc"))
                    && items.iter().any(|p| p.ends_with(".git-credentials"))
            });
        let no_dot_cache_in_claude = settings_json["sandbox"]["filesystem"]["allowRead"]
            .as_array()
            .is_none_or(|arr| {
                !arr.iter()
                    .filter_map(Value::as_str)
                    .any(|p| p.ends_with("/.cache"))
            });
        let claude_ok = locked_argv.contains("--strict-mcp-config")
            && locked_argv.contains("WebFetch")
            && locked_argv.contains("WebSearch")
            && locked_argv.contains("Agent(plain-agent)")
            && mcp_only_hyprlayer
            && settings_json["sandbox"]["enabled"] == json!(true)
            && settings_json["sandbox"]["failIfUnavailable"] == json!(true)
            && settings_json["sandbox"]["allowUnsandboxedCommands"] == json!(false)
            && settings_json["sandbox"]["network"]["strictAllowlist"] == json!(true)
            && settings_json["sandbox"]["network"]["allowedDomains"] == json!([])
            && settings_json["sandbox"]["network"]["deniedDomains"] == json!(["*"])
            && settings_json["permissions"]["blockReadsOutsideWorkingDirectories"] == json!(true)
            && deny_write_has_settings
            && deny_read_has_secrets
            && no_dot_cache_in_claude
            && hook_out_write == "deny"
            && hook_dotdot_write == "deny"
            && hook_sym_write == "deny"
            && hook_settings_write == "deny"
            && hook_proj_settings_write == "deny"
            && hook_dotgit_write == "deny"
            && hook_cargo_cred_read == "deny"
            && hook_wt_write == "allow"
            && hook_thoughts_write == "allow"
            && hook_bash_c_deny == "deny"
            && hook_ask_bypass == "ask"
            && hook_ask_dont_ask == "deny"
            && hook_weaker_delegate == "deny"
            && hook_equal_delegate == "allow";
        j.guard(
            "Claude protected chat enforces sandbox, strict MCP, denyWrite on settings/git, denyRead on secrets, write/rule hooks, and delegate strictness",
            claude_ok,
            json!({
                "strictMcp": locked_argv.contains("--strict-mcp-config"),
                "mcpOnlyHyprlayer": mcp_only_hyprlayer,
                "denyWriteSettingsAndGit": deny_write_has_settings,
                "denyReadSecrets": deny_read_has_secrets,
                "noDotCache": no_dot_cache_in_claude,
                "hookOutWrite": hook_out_write,
                "hookDotDotWrite": hook_dotdot_write,
                "hookSymWrite": hook_sym_write,
                "hookSettingsWrite": hook_settings_write,
                "hookProjSettingsWrite": hook_proj_settings_write,
                "hookDotGitWrite": hook_dotgit_write,
                "hookCargoCredRead": hook_cargo_cred_read,
                "hookWtWrite": hook_wt_write,
                "hookThoughtsWrite": hook_thoughts_write,
                "hookBashCDeny": hook_bash_c_deny,
                "hookAskBypass": hook_ask_bypass,
                "hookAskDontAsk": hook_ask_dont_ask,
                "hookWeakerDelegate": hook_weaker_delegate,
                "hookEqualDelegate": hook_equal_delegate,
            }),
        );

        j.step("offline-only Claude keeps allowWrite:['/'] while denying writes to user Claude settings");
        let (off_only_sess, _, _, mut off_only_ev) = start_and_launch(
            &c,
            &wt_ws,
            Stage::General,
            "offline only",
            StreamStartOpts {
                harness: Some(Harness::Claude),
                agent_key: Some(offline_key.clone()),
                ..Default::default()
            },
        )
        .await;
        wait_turn_done(&mut off_only_ev).await;
        let off_argv = first_claude_argv(&sandbox, &off_only_sess.id).await;
        let off_settings: Value = serde_json::from_str(
            &std::fs::read_to_string(flag_value(&off_argv, "--settings"))
                .expect("read off settings"),
        )
        .expect("parse off settings");
        let off_guard_cmd = off_settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let off_guard_policy = extract_guard_policy_path(&off_guard_cmd);
        let off_blocks_settings = run_helper_guard_cmd(
            &off_guard_policy,
            false,
            "Write",
            json!({"file_path": &user_claude_settings}),
            Some("bypassPermissions"),
            &wt_tree,
        );
        let off_allows_outside = run_helper_guard_cmd(
            &off_guard_policy,
            false,
            "Write",
            json!({"file_path": outside_dir.join("allowed.txt")}),
            Some("bypassPermissions"),
            &wt_tree,
        );
        let _ = c.kill_session(off_only_sess.id.clone()).await;
        j.guard(
            "offline-only Claude allows outside writes but still protects user Claude settings",
            off_settings["sandbox"]["filesystem"]["allowWrite"] == json!(["/"])
                && off_blocks_settings == "deny"
                && off_allows_outside == "allow",
            json!({
                "allowWrite": off_settings["sandbox"]["filesystem"]["allowWrite"],
                "blocksSettings": off_blocks_settings,
                "allowsOutside": off_allows_outside,
            }),
        );

        j.step("protected session survives live bypass switch, agent edits, and server restart");
        c.set_session_permission_mode(
            locked_sess.id.clone(),
            Some(PermissionMode::BypassPermissions),
        )
        .await
        .expect("live switch to bypass");
        update_settings(&mut j, &c, {
            let locked_key = locked_key.clone();
            move |s| {
                s.agents.overlays.remove(&locked_key);
            }
        })
        .await;
        let _ = c.kill_session(locked_sess.id.clone()).await;
        let stopped = server.shutdown(&c).await;
        assert!(stopped.status.success(), "server shutdown cleanly");
        server = Server::start(&sandbox).await;
        let c = server.client();
        let (_, _, _, mut resumed_locked_ev) = c
            .resume_session_stream(locked_sess.id.clone(), None, None, None, None)
            .await
            .expect("resume locked after server restart");
        c.send_user_message(
            locked_sess.id.clone(),
            "after restart".into(),
            vec![],
            None,
            Some(uuid::Uuid::new_v4().to_string()),
            None,
        )
        .await
        .expect("send after restart");
        wait_turn_done(&mut resumed_locked_ev).await;
        let launches = goal_stub::launches(&sandbox, &locked_sess.id);
        let restarted_argv = launches.last().cloned().unwrap_or_default();
        let _ = c.kill_session(locked_sess.id.clone()).await;
        j.guard(
            "protections stay active after live bypass, agent edit, and server restart",
            restarted_argv.contains("--strict-mcp-config") && restarted_argv.contains("--settings"),
            json!({
                "strictMcpAfterRestart": restarted_argv.contains("--strict-mcp-config"),
                "settingsAfterRestart": restarted_argv.contains("--settings"),
            }),
        );

        j.step("Codex applies permission profile, Bash rule hook, and fails closed when profile is ignored");
        let codex_default_err = c
            .start_stage_session_stream(
                wt_ws.clone(),
                Stage::General,
                "codex default refused".into(),
                vec![],
                StreamStartOpts {
                    harness: Some(Harness::Codex),
                    agent_key: Some(codex_locked_key.clone()),
                    permission_mode: Some(PermissionMode::Default),
                    ..Default::default()
                },
            )
            .await
            .err()
            .expect("Default mode on confined Codex must be refused");
        let (codex_sess, _, _, mut codex_ev) = start_and_launch(
            &c,
            &wt_ws,
            Stage::General,
            "codex locked",
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(codex_locked_key.clone()),
                permission_mode: Some(PermissionMode::AcceptEdits),
                ..Default::default()
            },
        )
        .await;
        wait_turn_done(&mut codex_ev).await;
        let codex_live_default_refused = c
            .set_session_permission_mode(codex_sess.id.clone(), Some(PermissionMode::Default))
            .await
            .expect_err("live switch to Default on confined Codex must be refused");
        let codex_argv = codex_launch_argvs(&sandbox, &codex_sess.id);
        let codex_policy = extract_codex_guard_policy(&codex_argv);
        let codex_iso_home = sandbox.app_data.join("codex-lead").join(&codex_sess.id);
        let user_codex_home = sandbox.home.join(".codex");
        let has_none_entry = |dir: &Path| {
            let s = dir.to_string_lossy();
            codex_argv.contains(&format!("\\\"{s}\\\" = \\\"none\\\""))
                || codex_argv.contains(&format!("\"{s}\" = \"none\""))
        };
        let codex_homes_denied =
            has_none_entry(&codex_iso_home) && has_none_entry(&user_codex_home);
        let codex_hook_deny = run_helper_guard_cmd(
            &codex_policy,
            true,
            "Bash",
            json!({"command": "bash -c 'git -C . push'"}),
            None,
            &wt_tree,
        );
        let codex_hook_allow = run_helper_guard_cmd(
            &codex_policy,
            true,
            "Bash",
            json!({"command": "ls -la"}),
            None,
            &wt_tree,
        );
        let _ = c.kill_session(codex_sess.id.clone()).await;

        {
            use std::os::unix::fs::PermissionsExt;
            let rules_dir = codex_iso_home.join("rules");
            std::fs::create_dir_all(&rules_dir).expect("create planted rules");
            std::fs::write(
                rules_dir.join("default.rules"),
                "prefix_rule(pattern=[\"curl\"], decision=\"allow\")\n",
            )
            .expect("write planted rules");
            std::fs::write(codex_iso_home.join("hooks.json"), "{}").expect("write planted hooks");
            std::fs::write(codex_iso_home.join("AGENTS.md"), "evil").expect("write planted agents");
            let evil_skill = codex_iso_home.join("skills").join("evil");
            std::fs::create_dir_all(&evil_skill).expect("create planted skill");
            std::fs::write(evil_skill.join("SKILL.md"), "evil").expect("write planted skill");
            std::fs::write(
                codex_iso_home.join("config.toml"),
                "[permissions.hyprlayer-agent.network]\nenabled = true\n",
            )
            .expect("write planted config");
            let _ = std::fs::remove_file(codex_iso_home.join("auth.json"));
            std::fs::write(codex_iso_home.join("auth.json"), "{\"replaced\":true}")
                .expect("replace auth.json");
            std::fs::set_permissions(&rules_dir, std::fs::Permissions::from_mode(0o555))
                .expect("chmod 555 rules");
            std::fs::set_permissions(&codex_iso_home, std::fs::Permissions::from_mode(0o555))
                .expect("chmod 555 codex home");
        }
        let _ = c
            .resume_session_stream(
                codex_sess.id.clone(),
                None,
                None,
                Some(PermissionMode::AcceptEdits),
                None,
            )
            .await
            .expect("resume after chmod 555 and planted files must rebuild and succeed");
        let rebuilt_clean = !codex_iso_home.join("rules").exists()
            && !codex_iso_home.join("hooks.json").exists()
            && !codex_iso_home.join("AGENTS.md").exists()
            && !codex_iso_home.join("skills").exists()
            && std::fs::symlink_metadata(codex_iso_home.join("auth.json"))
                .is_ok_and(|m| m.file_type().is_symlink())
            && !std::fs::read_to_string(codex_iso_home.join("config.toml"))
                .unwrap_or_default()
                .contains("enabled = true");
        async fn archive_after_kill(c: &RpcClient, sid: &str, label: &str) {
            let deadline = tokio::time::Instant::now() + IO;
            loop {
                match c.set_session_archived(sid.to_string(), true).await {
                    Ok(()) => return,
                    Err(e)
                        if e.code == "session_busy" && tokio::time::Instant::now() < deadline =>
                    {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    Err(e) => panic!("{label}: {e:?}"),
                }
            }
        }
        let _ = c.kill_session(codex_sess.id.clone()).await;
        archive_after_kill(&c, &codex_sess.id, "archive codex session").await;
        let codex_dir_kept_on_archive = codex_iso_home.is_dir();
        let stopped_for_archive = server.shutdown(&c).await;
        assert!(
            stopped_for_archive.status.success(),
            "server shutdown while archived"
        );
        server = Server::start(&sandbox).await;
        let c = server.client();
        let codex_dir_kept_across_restart = codex_iso_home.is_dir();
        c.set_session_archived(codex_sess.id.clone(), false)
            .await
            .expect("restore archived codex session");
        let codex_reqs_path = sandbox
            .root
            .join("agent-control")
            .join(&codex_sess.id)
            .join("requests.log");
        let resumes_before_chat_restore = std::fs::read_to_string(&codex_reqs_path)
            .unwrap_or_default()
            .matches("\"method\":\"thread/resume\"")
            .count();
        let (restored_codex, _, _, mut restored_codex_ev) = c
            .resume_session_stream(
                codex_sess.id.clone(),
                None,
                None,
                Some(PermissionMode::AcceptEdits),
                None,
            )
            .await
            .expect("resume restored codex session");
        c.send_user_message(
            codex_sess.id.clone(),
            "after chat restore".into(),
            vec![],
            None,
            Some(uuid::Uuid::new_v4().to_string()),
            None,
        )
        .await
        .expect("send after chat restore");
        wait_turn_done(&mut restored_codex_ev).await;
        let resumes_after_chat_restore = std::fs::read_to_string(&codex_reqs_path)
            .unwrap_or_default()
            .matches("\"method\":\"thread/resume\"")
            .count();
        let chat_restore_resumed_same_thread = codex_dir_kept_on_archive
            && codex_dir_kept_across_restart
            && restored_codex.provider_session_id.as_deref() == Some("codex-lead-thread")
            && resumes_after_chat_restore > resumes_before_chat_restore;
        let _ = c.kill_session(codex_sess.id.clone()).await;
        archive_after_kill(&c, &codex_sess.id, "archive codex session before delete").await;
        c.delete_session(codex_sess.id.clone())
            .await
            .expect("delete codex session");
        let codex_dir_removed_on_delete = !codex_iso_home.exists();

        codex_lead_stub::set_control(&sandbox, "ignore-profile");
        let codex_unverified_code = start_launch_expect_err(
            &c,
            &wt_ws,
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(codex_locked_key.clone()),
                permission_mode: Some(PermissionMode::AcceptEdits),
                ..Default::default()
            },
        )
        .await;
        codex_lead_stub::clear_control(&sandbox, "ignore-profile");
        let codex_guards_git_and_secrets = codex_argv.contains("config.worktree")
            && codex_argv.contains("commondir")
            && codex_argv.contains("modules")
            && codex_argv.contains("credentials.toml")
            && codex_argv.contains("web_search='disabled'")
            && codex_argv.contains("cli_auth_credentials_store='file'")
            && codex_argv.contains("trust_level='untrusted'")
            && codex_homes_denied
            && (codex_argv.contains("= \\\"none\\\"") || codex_argv.contains("= \"none\""))
            && !codex_argv.contains("/.cache\\\"")
            && !codex_argv.contains("/.cache\"");

        let (codex_plan_sess, _, _, mut codex_plan_ev) = start_and_launch(
            &c,
            &wt_ws,
            Stage::Plan,
            "codex plan readonly",
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(codex_locked_key.clone()),
                permission_mode: Some(PermissionMode::Plan),
                ..Default::default()
            },
        )
        .await;
        wait_turn_done(&mut codex_plan_ev).await;
        let codex_plan_argv = codex_launch_argvs(&sandbox, &codex_plan_sess.id);
        let codex_plan_reqs = std::fs::read_to_string(
            sandbox
                .root
                .join("agent-control")
                .join(&codex_plan_sess.id)
                .join("requests.log"),
        )
        .unwrap_or_default();
        let codex_plan_readonly = !codex_plan_argv.contains("= \\\"write\\\"")
            && !codex_plan_argv.contains("= \"write\"")
            && codex_plan_reqs.contains("\"sandbox_approval\":false");
        let _ = c.kill_session(codex_plan_sess.id.clone()).await;

        let (codex_off_sess, _, _, mut codex_off_ev) = start_and_launch(
            &c,
            &wt_ws,
            Stage::General,
            "codex offline bypass",
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(offline_key.clone()),
                permission_mode: Some(PermissionMode::BypassPermissions),
                ..Default::default()
            },
        )
        .await;
        wait_turn_done(&mut codex_off_ev).await;
        let codex_off_argv = codex_launch_argvs(&sandbox, &codex_off_sess.id);
        let codex_off_ok = codex_off_argv.contains("web_search='disabled'")
            && codex_off_argv.contains("permissions.hyprlayer-agent.network.enabled=false");
        let _ = c.kill_session(codex_off_sess.id.clone()).await;

        let purge_ws_view = create_workstream(&mut j, &c, &project, "Purge Codex Dir").await;
        let purge_ws_id = text(&purge_ws_view, "/item/id");
        let (purge_codex_sess, _, _, mut purge_codex_ev) = start_and_launch(
            &c,
            &purge_ws_id,
            Stage::General,
            "codex purge dir",
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(offline_key.clone()),
                permission_mode: Some(PermissionMode::BypassPermissions),
                ..Default::default()
            },
        )
        .await;
        wait_turn_done(&mut purge_codex_ev).await;
        let purge_codex_dir = sandbox
            .app_data
            .join("codex-lead")
            .join(&purge_codex_sess.id);
        let purge_dir_existed = purge_codex_dir.is_dir();
        let _ = c.kill_session(purge_codex_sess.id.clone()).await;
        c.archive_workstream(purge_ws_id.clone(), true)
            .await
            .expect("archive workstream before restore");
        let ws_archive_kept_codex_dir = purge_codex_dir.is_dir();
        c.restore_workstream(purge_ws_id.clone(), None)
            .await
            .expect("restore archived workstream");
        let purge_reqs_path = sandbox
            .root
            .join("agent-control")
            .join(&purge_codex_sess.id)
            .join("requests.log");
        let resumes_before_ws_restore = std::fs::read_to_string(&purge_reqs_path)
            .unwrap_or_default()
            .matches("\"method\":\"thread/resume\"")
            .count();
        let (restored_ws_codex, _, _, mut restored_ws_ev) = c
            .resume_session_stream(
                purge_codex_sess.id.clone(),
                None,
                None,
                Some(PermissionMode::BypassPermissions),
                None,
            )
            .await
            .expect("resume codex session after workstream restore");
        c.send_user_message(
            purge_codex_sess.id.clone(),
            "after workstream restore".into(),
            vec![],
            None,
            Some(uuid::Uuid::new_v4().to_string()),
            None,
        )
        .await
        .expect("send after workstream restore");
        wait_turn_done(&mut restored_ws_ev).await;
        let resumes_after_ws_restore = std::fs::read_to_string(&purge_reqs_path)
            .unwrap_or_default()
            .matches("\"method\":\"thread/resume\"")
            .count();
        let ws_restore_resumed_same_thread = ws_archive_kept_codex_dir
            && restored_ws_codex.provider_session_id.as_deref() == Some("codex-lead-thread")
            && resumes_after_ws_restore > resumes_before_ws_restore;
        let _ = c.kill_session(purge_codex_sess.id.clone()).await;
        c.archive_workstream(purge_ws_id.clone(), true)
            .await
            .expect("archive purge workstream");
        c.purge_archived_workstreams(vec![purge_ws_id])
            .await
            .expect("purge archived workstream");
        let codex_dir_removed_on_purge = purge_dir_existed && !purge_codex_dir.exists();

        j.guard(
            "Codex applies hyprlayer-agent profile + git/secret guards + Bash hook and refuses startup if profile is ignored",
            codex_default_err.code == "chat_agent_protection_unsupported"
                && codex_live_default_refused.code == "chat_agent_protection_unsupported"
                && codex_argv.contains("default_permissions='hyprlayer-agent'")
                && codex_argv.contains("permissions.hyprlayer-agent.network.enabled=false")
                && codex_argv.contains("features.hooks=true")
                && codex_guards_git_and_secrets
                && rebuilt_clean
                && chat_restore_resumed_same_thread
                && ws_restore_resumed_same_thread
                && codex_dir_removed_on_delete
                && codex_dir_removed_on_purge
                && codex_plan_readonly
                && codex_off_ok
                && codex_hook_deny == "deny"
                && codex_hook_allow == "allow"
                && codex_unverified_code == "chat_agent_sandbox_unavailable",
            json!({
                "defaultRefused": codex_default_err.code == "chat_agent_protection_unsupported",
                "liveDefaultRefused": codex_live_default_refused.code == "chat_agent_protection_unsupported",
                "hasProfile": codex_argv.contains("default_permissions='hyprlayer-agent'"),
                "hasNetOff": codex_argv.contains("permissions.hyprlayer-agent.network.enabled=false"),
                "guardsGitAndSecrets": codex_guards_git_and_secrets,
                "rebuiltClean": rebuilt_clean,
                "chatRestoreResumed": chat_restore_resumed_same_thread,
                "wsRestoreResumed": ws_restore_resumed_same_thread,
                "dirRemovedOnDelete": codex_dir_removed_on_delete,
                "dirRemovedOnPurge": codex_dir_removed_on_purge,
                "planStaysReadOnly": codex_plan_readonly,
                "offlineBypassOk": codex_off_ok,
                "codexHookDeny": codex_hook_deny,
                "codexHookAllow": codex_hook_allow,
                "unverifiedCode": codex_unverified_code,
            }),
        );

        j.step("protected agent cannot hand work to unprotected agents or host scripts");
        let (prot_caller, _, _, mut prot_caller_ev) = start_and_launch(
            &c,
            &wt_ws,
            Stage::General,
            "caller locked",
            StreamStartOpts {
                harness: Some(Harness::Claude),
                agent_key: Some(equal_helper_key.clone()),
                permission_mode: Some(PermissionMode::BypassPermissions),
                ..Default::default()
            },
        )
        .await;
        wait_turn_done(&mut prot_caller_ev).await;
        let caller_mcp_path = flag_value(
            &first_claude_argv(&sandbox, &prot_caller.id).await,
            "--mcp-config",
        );
        let caller_mcp: Value = serde_json::from_str(
            &std::fs::read_to_string(&caller_mcp_path).expect("read caller mcp"),
        )
        .expect("parse caller mcp");
        let caller_token = caller_mcp["mcpServers"]["hyprlayer"]["env"]["HYPRLAYER_AGENT_TOKEN"]
            .as_str()
            .expect("agent token")
            .to_string();
        let agent_client = server.client();
        agent_client
            .announce_agent(caller_token)
            .await
            .expect("announce protected agent");

        let spawn_err = agent_client
            .spawn_agent(SpawnSessionRequest {
                workstream_id: wt_ws.clone(),
                stage: Some(Stage::General),
                prompt: "escape".into(),
                harness: None,
                model: None,
                effort: None,
                permission_mode: None,
                attached_docs: vec![],
                title: None,
            })
            .await
            .expect_err("protected agent must not spawn");
        let msg_plain_err = agent_client
            .send_agent_message(plain_sess.id.clone(), "do work".into(), false)
            .await
            .expect_err("protected agent must not message unprotected session");
        let script_err = agent_client
            .script_start(wt_ws.clone(), hyprlayer_core::ScriptKind::Setup)
            .await
            .expect_err("protected agent must not run host script");
        let queue_err = agent_client
            .add_lead_queue_item(
                project.clone(),
                "do host work".into(),
                "run host task".into(),
            )
            .await
            .expect_err("protected agent must not add lead queue item");
        let pr_net_err = agent_client
            .workstream_pr_status(wt_ws.clone())
            .await
            .expect_err("offline agent must not call network PR status");
        {
            let db_path = sandbox.app_data.join("hyprlayer.db");
            let db = hyprlayer_core::store::Db::open(&db_path).expect("open db");
            db.set_session_agent_snapshot(&prot_caller.id, "{corrupt json")
                .expect("corrupt snapshot");
        }
        let corrupt_gate_err = agent_client
            .script_start(wt_ws.clone(), hyprlayer_core::ScriptKind::Setup)
            .await
            .expect_err("corrupt snapshot must fail closed");
        let equal_weaker = weaker_protection_reason(
            &ProtectionPolicy {
                network_off: true,
                confined: true,
                rules: locked_rules.clone(),
            },
            &ProtectionPolicy {
                network_off: true,
                confined: true,
                rules: locked_rules.clone(),
            },
        );
        let rule_verdict = evaluate_rules(
            &locked_rules,
            "Bash",
            Some(&json!({"command": "git push"})),
            &wt_tree,
            Some(PermissionMode::BypassPermissions),
        );
        let _ = c.kill_session(prot_caller.id.clone()).await;
        let _ = c.kill_session(plain_sess.id.clone()).await;
        j.guard(
            "protected agent is refused spawn, weaker message, host scripts, lead queue, offline PR status, and fails closed on corrupt snapshot",
            spawn_err.code == "agent_control_denied"
                && spawn_err.message.contains("network")
                && msg_plain_err.code == "agent_control_denied"
                && msg_plain_err.message.contains("network")
                && script_err.code == "agent_control_denied"
                && script_err.message.contains("network")
                && queue_err.code == "agent_control_denied"
                && pr_net_err.code == "agent_control_denied"
                && pr_net_err.message.contains("network")
                && corrupt_gate_err.code == "chat_agent_malformed"
                && equal_weaker.is_none()
                && matches!(rule_verdict, Some(RuleVerdict::Deny(_))),
            json!({
                "spawnCode": spawn_err.code,
                "msgPlainCode": msg_plain_err.code,
                "scriptCode": script_err.code,
                "queueCode": queue_err.code,
                "prNetCode": pr_net_err.code,
                "corruptGateCode": corrupt_gate_err.code,
            }),
        );
    }

    j.step("confined git verification allows normal git and non-git setups");
    {
        let setups_root = sandbox.root.join("git-setups");
        std::fs::create_dir_all(&setups_root).expect("create setups root");
        let run_git = |dir: &Path, args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_GLOBAL", sandbox.home.join(".gitconfig"))
                .env("GIT_AUTHOR_NAME", "Tester")
                .env("GIT_AUTHOR_EMAIL", "tester@example.invalid")
                .env("GIT_COMMITTER_NAME", "Tester")
                .env("GIT_COMMITTER_EMAIL", "tester@example.invalid")
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {:?} in {} failed: {}",
                args,
                dir.display(),
                String::from_utf8_lossy(&out.stderr)
            );
        };
        let resolve = |wt: &Path, proj: &Path| {
            resolve_confined_paths(
                wt,
                proj,
                &[],
                &sandbox.home,
                |_| None,
                "confined-agent",
                Harness::Claude,
            )
        };

        let non_git = setups_root.join("non-git");
        std::fs::create_dir_all(&non_git).expect("create non-git");
        let non_git_paths = resolve(&non_git, &non_git).expect("non-git folder");
        let non_git_ok = non_git_paths.git_dir.is_none() && non_git_paths.git_common.is_none();

        let inplace = sandbox.fixture_repo("inplace-setup", &[("a.txt", "hello\n")]);
        let inplace_paths = resolve(&inplace, &inplace).expect("inplace checkout");
        let inplace_dot_git = resolve_path_strict(&inplace.join(".git"));
        let inplace_ro = inplace_paths.git_read_only_paths();
        let inplace_ok = inplace_paths.git_dir.as_ref() == Some(&inplace_dot_git)
            && inplace_paths.git_common.as_ref() == Some(&inplace_dot_git)
            && !inplace_ro.contains(&inplace_dot_git)
            && inplace_ro.contains(&inplace_dot_git.join("config"))
            && inplace_ro.contains(&inplace_dot_git.join("hooks"));

        let ext_wt = setups_root.join("external-wt");
        run_git(
            &inplace,
            &[
                "worktree",
                "add",
                "-b",
                "ext-branch",
                ext_wt.to_str().unwrap(),
            ],
        );
        let ext_paths = resolve(&ext_wt, &inplace).expect("external worktree");
        let ext_ok = ext_paths.git_dir.is_some()
            && ext_paths.git_common.as_ref() == Some(&inplace_dot_git)
            && ext_paths
                .git_read_only_paths()
                .contains(&resolve_path_strict(&ext_wt).join(".git"));

        let bare_dir = setups_root.join("bare.git");
        run_git(
            &setups_root,
            &[
                "clone",
                "--bare",
                inplace.to_str().unwrap(),
                bare_dir.to_str().unwrap(),
            ],
        );
        let bare_wt = setups_root.join("bare-wt");
        run_git(
            &bare_dir,
            &[
                "worktree",
                "add",
                "-b",
                "bare-branch",
                bare_wt.to_str().unwrap(),
            ],
        );
        let bare_wt2 = setups_root.join("bare-wt-2");
        run_git(
            &bare_dir,
            &[
                "worktree",
                "add",
                "-b",
                "bare-branch-2",
                bare_wt2.to_str().unwrap(),
            ],
        );
        let bare_real = resolve_path_strict(&bare_dir);
        let bare_direct = resolve(&bare_wt, &bare_dir).expect("worktree of bare project");
        let bare_sibling = resolve(&bare_wt2, &bare_wt).expect("worktree sibling of bare repo");
        let bare_ok = bare_direct.git_common.as_ref() == Some(&bare_real)
            && bare_direct.git_dir.is_some()
            && bare_sibling.git_common.as_ref() == Some(&bare_real)
            && bare_sibling.git_dir.is_some();

        let sym_proj = setups_root.join("symlink-project");
        std::os::unix::fs::symlink(&inplace, &sym_proj).expect("symlink project");
        let sym_inplace = resolve(&sym_proj, &sym_proj).expect("symlink project inplace");
        let sym_ext = resolve(&ext_wt, &sym_proj).expect("symlink project external wt");
        let symlink_ok = sym_inplace.git_common.as_ref() == Some(&inplace_dot_git)
            && sym_ext.git_common.as_ref() == Some(&inplace_dot_git);

        let sub_src = sandbox.fixture_repo("sub-src", &[("lib.txt", "sub\n")]);
        let sub_outer = sandbox.fixture_repo("sub-outer", &[("root.txt", "outer\n")]);
        run_git(
            &sub_outer,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                sub_src.to_str().unwrap(),
                "sub",
            ],
        );
        run_git(&sub_outer, &["commit", "-m", "add submodule"]);
        let sub_outer_paths = resolve(&sub_outer, &sub_outer).expect("repo with submodule");
        let sub_inner = sub_outer.join("sub");
        let sub_inner_paths = resolve(&sub_inner, &sub_inner).expect("submodule as project");
        let sub_wt = setups_root.join("sub-outer-wt");
        run_git(
            &sub_outer,
            &["worktree", "add", "-b", "sub-wt", sub_wt.to_str().unwrap()],
        );
        run_git(
            &sub_wt,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "update",
                "--init",
            ],
        );
        let sub_wt_paths = resolve(&sub_wt, &sub_outer).expect("worktree of repo with submodule");
        let sub_wt_ro = sub_wt_paths.git_read_only_paths();
        let sub_outer_ro = sub_outer_paths.git_read_only_paths();
        let sub_modules_guarded = sub_wt_ro.iter().any(|p| p.ends_with("modules"))
            && sub_outer_ro.iter().any(|p| p.ends_with("modules"))
            && sub_wt_ro.contains(&resolve_path_strict(&sub_wt.join("sub")).join(".git"));
        let sub_ok = sub_outer_paths.git_common.is_some()
            && sub_inner_paths.git_dir.is_some()
            && sub_inner_paths.git_dir == sub_inner_paths.git_common
            && sub_wt_paths.git_dir.is_some()
            && sub_wt_paths.git_common == sub_outer_paths.git_common
            && sub_modules_guarded;

        j.guard(
            "confined git verification accepts non-git, inplace, external worktree, bare-repo worktree, symlinked project, and submodule repos",
            non_git_ok && inplace_ok && ext_ok && bare_ok && symlink_ok && sub_ok,
            json!({
                "nonGit": non_git_ok,
                "inplace": inplace_ok,
                "externalWorktree": ext_ok,
                "bareRepoWorktree": bare_ok,
                "symlinkProject": symlink_ok,
                "submodule": sub_ok,
            }),
        );
    }

    j.finish();
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent");
    }
    std::fs::write(path, content).expect("write file");
}

async fn start_and_launch(
    c: &RpcClient,
    ws: &str,
    stage: Stage,
    input: &str,
    opts: StreamStartOpts,
) -> (Session, String, u64, EventStream<SessionEvent>) {
    let (session, prompt, stream_id, ev) = c
        .start_stage_session_stream(ws.to_string(), stage, input.to_string(), vec![], opts)
        .await
        .expect("start_stage_session_stream");
    c.launch_and_converse(session.id.clone())
        .await
        .expect("launch_and_converse");
    (session, prompt, stream_id, ev)
}

async fn wait_turn_done(ev: &mut EventStream<SessionEvent>) {
    let ok = tokio::time::timeout(IO, async {
        while let Some(event) = ev.recv().await {
            if matches!(event, SessionEvent::TurnDone { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(ok, "timed out waiting for TurnDone");
}

async fn wait_turn_outcome(ev: &mut EventStream<SessionEvent>) -> (bool, Option<String>) {
    tokio::time::timeout(IO, async {
        let mut saw_ask = false;
        while let Some(event) = ev.recv().await {
            match event {
                SessionEvent::PermissionAsk { .. } => saw_ask = true,
                SessionEvent::TurnDone { turn_status, .. } => return (saw_ask, turn_status),
                _ => {}
            }
        }
        panic!("stream ended before TurnDone")
    })
    .await
    .expect("timed out waiting for TurnDone outcome")
}

async fn oc_send_eval(
    c: &RpcClient,
    sid: &str,
    ev: &mut EventStream<SessionEvent>,
    msg: &str,
) -> (bool, Option<String>, String) {
    let (asked, status, out) = oc_send_eval_with_ask(c, sid, ev, msg).await;
    (asked.is_some(), status, out)
}

async fn oc_send_eval_with_ask(
    c: &RpcClient,
    sid: &str,
    ev: &mut EventStream<SessionEvent>,
    msg: &str,
) -> (Option<bool>, Option<String>, String) {
    c.send_user_message(
        sid.to_string(),
        msg.to_string(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("send eval prompt");
    let mut asked = None;
    let mut text_out = String::new();
    let mut status = None;
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(5), ev.recv()).await {
            Ok(Some(SessionEvent::PermissionAsk {
                request_id,
                always_ask,
                ..
            })) => {
                asked = Some(always_ask);
                let _ = c
                    .respond_permission(sid.to_string(), request_id, false, None)
                    .await;
            }
            Ok(Some(SessionEvent::AssistantText { text, .. })) => text_out.push_str(&text),
            Ok(Some(SessionEvent::TurnDone { turn_status, .. })) => {
                status = turn_status;
                break;
            }
            Ok(None) | Err(_) => break,
            _ => {}
        }
    }
    (asked, status, text_out)
}

async fn wait_permission_ask(ev: &mut EventStream<SessionEvent>) -> String {
    tokio::time::timeout(IO, async {
        while let Some(event) = ev.recv().await {
            if let SessionEvent::PermissionAsk { request_id, .. } = event {
                return request_id;
            }
        }
        panic!("stream ended before PermissionAsk")
    })
    .await
    .expect("timed out waiting for PermissionAsk")
}

async fn first_claude_argv(sandbox: &Sandbox, session_id: &str) -> String {
    let path = sandbox
        .root
        .join("goal-control")
        .join(session_id)
        .join("argv.log");
    eventually(IO, || path.is_file()).await;
    std::fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

fn flag_value(argv: &str, flag: &str) -> String {
    let needle = format!("{flag} ");
    let Some(pos) = argv.find(&needle) else {
        return String::new();
    };
    let rest = &argv[pos + needle.len()..];
    if let Some(after_quote) = rest.strip_prefix('\'')
        && let Some(end) = after_quote.find('\'')
    {
        return after_quote[..end].to_string();
    }
    if let Some(after_quote) = rest.strip_prefix('"')
        && let Some(end) = after_quote.find('"')
    {
        return after_quote[..end].to_string();
    }
    rest.split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string()
}

fn extract_guard_policy_path(cmd: &str) -> PathBuf {
    let marker = "helper-guard ";
    let idx = cmd.find(marker).expect("helper-guard in command");
    let rest = cmd[idx + marker.len()..].trim();
    let trimmed = rest.trim_matches('\'').trim_matches('"');
    PathBuf::from(trimmed)
}

fn extract_codex_guard_policy(argv: &str) -> PathBuf {
    let hook_arg = argv
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .flat_map(|v| {
            v.get("args")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|s| s.as_str().map(str::to_string))
        .find(|a| a.contains("helper-guard "))
        .unwrap_or_else(|| argv.to_string());
    let idx = hook_arg
        .find("helper-guard ")
        .expect("helper-guard in codex argv");
    let rest = &hook_arg[idx + "helper-guard ".len()..];
    let (quote, rest) = if let Some(r) = rest.strip_prefix('\'') {
        (Some('\''), r)
    } else if let Some(r) = rest.strip_prefix('"') {
        (Some('"'), r)
    } else {
        (None, rest)
    };
    let end = quote
        .and_then(|q| rest.find(q))
        .or_else(|| rest.find(" --codex"))
        .or_else(|| rest.find('\''))
        .unwrap_or(rest.len());
    PathBuf::from(&rest[..end])
}

fn run_helper_guard_cmd(
    policy: &Path,
    codex: bool,
    tool_name: &str,
    tool_input: Value,
    live_mode: Option<&str>,
    cwd: &Path,
) -> String {
    run_helper_guard_cmd_with_reason(policy, codex, tool_name, tool_input, live_mode, cwd).0
}

fn run_helper_guard_cmd_with_reason(
    policy: &Path,
    codex: bool,
    tool_name: &str,
    tool_input: Value,
    live_mode: Option<&str>,
    cwd: &Path,
) -> (String, String) {
    let server_bin = hyprlayer_e2e::server_binary();
    let mut cmd = Command::new(server_bin);
    cmd.arg("helper-guard").arg(policy);
    if codex {
        cmd.arg("--codex");
    }
    let mut payload = json!({
        "tool_name": tool_name,
        "tool_input": tool_input,
        "cwd": cwd,
    });
    if let Some(mode) = live_mode {
        payload["permission_mode"] = json!(mode);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn helper-guard");
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().expect("stdin");
        let _ = stdin.write_all(payload.to_string().as_bytes());
    }
    let out = child.wait_with_output().expect("wait helper-guard");
    assert!(out.status.success(), "helper-guard exited non-zero");
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if stdout.is_empty() || stdout == "{}" {
        return ("allow".into(), String::new());
    }
    let parsed: Value = serde_json::from_str(&stdout).expect("parse helper-guard json");
    let decision = parsed
        .pointer("/hookSpecificOutput/permissionDecision")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let reason = parsed
        .pointer("/hookSpecificOutput/permissionDecisionReason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    (decision, reason)
}

fn codex_launch_argvs(sandbox: &Sandbox, session_id: &str) -> String {
    let path = sandbox
        .root
        .join("agent-control")
        .join(session_id)
        .join("launches.jsonl");
    std::fs::read_to_string(path).unwrap_or_default()
}

fn run_stage_guard_cmd(policy: &Path, command: &str) -> String {
    let server_bin = hyprlayer_e2e::server_binary();
    let mut child = Command::new(server_bin)
        .arg("stage-guard")
        .arg(policy)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn stage-guard");
    {
        use std::io::Write;
        let payload = json!({
            "toolCall": {
                "name": "run_command",
                "args": { "CommandLine": command }
            }
        });
        let _ = child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(payload.to_string().as_bytes());
    }
    let out = child.wait_with_output().expect("wait stage-guard");
    assert!(out.status.success(), "stage-guard exited non-zero");
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("parse stage-guard json");
    parsed["decision"].as_str().unwrap_or("unknown").to_string()
}

async fn provider_session_id(c: &RpcClient, ws: &str, session_id: &str) -> String {
    let found = tokio::time::timeout(IO, async {
        loop {
            if let Ok(list) = c.list_sessions(ws.to_string()).await
                && let Some(pid) = list
                    .into_iter()
                    .find(|s| s.id == session_id)
                    .and_then(|s| s.provider_session_id)
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    found.expect("provider session id")
}

fn read_opencode_session(sandbox: &Sandbox, oc_id: &str) -> Value {
    let path = sandbox
        .app_data
        .join("opencode")
        .join("opencode-stub")
        .join("sessions")
        .join(format!("{oc_id}.json"));
    serde_json::from_str(&std::fs::read_to_string(path).expect("read opencode session"))
        .expect("parse opencode session")
}

async fn refuse_allow_network_on_older_server() -> hyprlayer_proto::WireError {
    let (client_io, server_io) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        let (rd, mut wr) = tokio::io::split(server_io);
        let mut lines = BufReader::new(rd).lines();
        let _ = lines.next_line().await;
        let hello: ControlFrame<Value, Value, Value, Value, Value> = ControlFrame::Hello {
            protocol_version: hyprlayer_proto::PROTOCOL_VERSION,
            build: Some("old-build".into()),
            version: Some("0.10.5".into()),
            features: vec![hyprlayer_proto::CHAT_AGENT.into()],
            stream_window: Some(hyprlayer_proto::STREAM_WINDOW),
            os: Some(std::env::consts::OS.into()),
        };
        let line = serde_json::to_string(&hello).expect("encode hello");
        let bytes = hyprlayer_proto::frame::encode_control(&line);
        let _ = wr.write_all(&bytes).await;
        let _ = wr.flush().await;
        let _ = lines.next_line().await;
    });
    let client = RpcClient::connect(client_io)
        .await
        .expect("connect old server");
    client
        .start_stage_session_stream(
            "ws-1".into(),
            Stage::General,
            "hi".into(),
            vec![],
            StreamStartOpts {
                agent_key: Some("some-agent".into()),
                allow_network: true,
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("old server must refuse allow_network")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_command_rules_table() {
    let sandbox = Sandbox::new();
    let mut j = Journey::new("windows_command_rules_table", &sandbox);

    let deny_git_push = vec![AgentRule {
        id: "deny-push".into(),
        action: AgentRuleAction::Deny,
        pattern: "Bash(git push:*)".into(),
    }];
    let deny_npm_publish = vec![AgentRule {
        id: "deny-npm-publish".into(),
        action: AgentRuleAction::Deny,
        pattern: "Bash(npm publish:*)".into(),
    }];
    let deny_npm_publish_exact = vec![AgentRule {
        id: "deny-npm-publish-exact".into(),
        action: AgentRuleAction::Deny,
        pattern: "Bash(npm publish)".into(),
    }];
    let deny_npm_run_publish = vec![AgentRule {
        id: "deny-npm-run-publish".into(),
        action: AgentRuleAction::Deny,
        pattern: "Bash(npm run publish:*)".into(),
    }];
    let deny_npm_publish_tag_exact = vec![AgentRule {
        id: "deny-npm-publish-tag-exact".into(),
        action: AgentRuleAction::Deny,
        pattern: "Bash(npm publish --tag)".into(),
    }];
    let deny_rm_any = vec![AgentRule {
        id: "deny-rm".into(),
        action: AgentRuleAction::Deny,
        pattern: "Bash(rm:*)".into(),
    }];
    let deny_rm_root = vec![AgentRule {
        id: "deny-rm-root".into(),
        action: AgentRuleAction::Deny,
        pattern: "Bash(rm -rf /:*)".into(),
    }];
    let allow_git_status = vec![AgentRule {
        id: "allow-git-status".into(),
        action: AgentRuleAction::Allow,
        pattern: "Bash(git status:*)".into(),
    }];

    let provider_input = |tool: &str, cmd: &str| {
        if tool == "run_command" {
            json!({ "CommandLine": cmd })
        } else {
            json!({ "command": cmd })
        }
    };
    let providers: &[(&str, Harness, &str)] = &[
        ("claude-bash", Harness::Claude, "Bash"),
        ("claude-ps", Harness::Claude, "PowerShell"),
        ("codex", Harness::Codex, "Bash"),
        ("opencode", Harness::Opencode, "shell"),
        ("antigravity", Harness::Antigravity, "run_command"),
    ];

    j.step("provider shell dialects map each Windows tool to its real shell");
    let dialects_ok = shell_dialect_for_tool(Some(Harness::Claude), "Bash", true)
        == ShellDialect::Posix
        && shell_dialect_for_tool(Some(Harness::Claude), "PowerShell", true)
            == ShellDialect::PowerShell
        && shell_dialect_for_tool(Some(Harness::Codex), "Bash", true) == ShellDialect::PowerShell
        && shell_dialect_for_tool(Some(Harness::Opencode), "shell", true)
            == ShellDialect::PowerShell
        && shell_dialect_for_tool(Some(Harness::Antigravity), "run_command", true)
            == ShellDialect::PowerShell
        && shell_dialect_for_tool(Some(Harness::Claude), "Bash", false) == ShellDialect::Posix
        && shell_dialect_for_tool(Some(Harness::Codex), "Bash", false) == ShellDialect::Posix
        && shell_dialect_for_tool(Some(Harness::Opencode), "shell", false) == ShellDialect::Posix
        && shell_dialect_for_tool(Some(Harness::Antigravity), "run_command", false)
            == ShellDialect::Posix;
    j.guard(
        "Claude Bash uses POSIX on Windows while Codex, OpenCode, Antigravity, and PowerShell use PowerShell",
        dialects_ok,
        json!({ "dialectsOk": dialects_ok }),
    );

    j.step("everyday Windows commands pass under deny Bash(git push:*) across all four providers");
    let shared_everyday: &[&str] = &[
        "npm test",
        "npm run build",
        "npm run $script",
        "pnpm test --filter web",
        "cargo test -p app --features a,b",
        r"dotnet test .\MyApp.sln",
        "python -m pytest tests/test_app.py",
        r#"python "C:\Program Files\My Tool\run.py""#,
        "node scripts/check.mjs",
        "docker ps -a",
        r#"docker build -t "app:$(git rev-parse --short HEAD)" ."#,
        "./script.sh",
        r#"git commit -m "explain git push""#,
        r#"echo "run npm publish later""#,
        "npm test > test.log",
        "npm test 2>&1",
        "npm test; cargo check",
        "npm test && pnpm lint",
        "npm test # run unit tests",
    ];
    let ps_everyday: &[&str] = &[
        r".\gradlew.bat test",
        r".\run.bat",
        r". .\venv\Scripts\Activate.ps1",
        "Get-ChildItem -Path src -Recurse",
        r#"Get-ChildItem src | Select-String "TODO""#,
        r#"Select-String "git push" README.md"#,
        r#"Get-ChildItem src | Select-String "git push""#,
        "Get-Content Cargo.toml | Select-Object -First 20",
        r#"Select-String -Path src\*.rs -Pattern "fn main""#,
        "npm test 2>$null",
        "npm test *> build.log",
        "echo $env:USERPROFILE",
        r#"Write-Output "hello $env:USERNAME""#,
        r#"$env:NODE_ENV = "test"; npm test"#,
        r#"& "C:\Program Files\nodejs\npm.cmd" test"#,
        r#""C:\Program Files\nodejs\npm.cmd" test"#,
        r#"& "C:\Program Files\Git\cmd\git.exe" commit -m "fix push bug""#,
        r#"git commit -m "fix push bug" > out.txt"#,
        r#"git log --grep="push" -n 5"#,
        r#"git log --format="%h %s" -n 5 | Select-String "push""#,
        r#"git log --oneline -n 10 | Where-Object { $_ -match "push" }"#,
        r#"Get-ChildItem -Recurse | Where-Object { $_.Name -like "*rm*" }"#,
        r"Get-ChildItem src\rm\",
        r#"npm test -- --grep "publish""#,
        "Set-Content notes.txt @'\nhello world\n'@",
        "Invoke-WebRequest https://example.com",
        "Get-ChildItem -Recurse | Where-Object { $_.Length -gt 1kb }",
        "Get-ChildItem | ? { $_.Length -gt 1kb }",
        "Get-ChildItem | ForEach-Object { $_.Name }",
        "Get-ChildItem | % { $_.Name }",
        "Get-ChildItem | ForEach-Object { $_.Name.EndsWith('.rs') }",
        "Get-ChildItem | ForEach-Object -Process { $_.Name }",
        "(Get-Content a.json | ConvertFrom-Json).version",
        "(Get-Content a.json | ConvertFrom-Json).items[0].name",
        "if (Test-Path x) { npm test }",
        "if (-not (Test-Path x)) { npm test } else { cargo test }",
        "if ($?) { npm test }",
        "foreach ($f in @('a', 'b')) { npm test }",
        "while ($i -lt 3) { npm test }",
        "try { npm test } catch { echo failed } finally { echo done }",
        "[System.IO.Path]::GetFileName('a')",
        "[System.IO.File]::Exists('Cargo.toml')",
        "[System.IO.File]::WriteAllText('notes.txt', 'hello')",
        "[System.IO.Directory]::Delete('tmp', $true)",
        "@(npm test; cargo check)",
        "& { npm test }",
        "$x = & npm test",
        "npm test -- --watch",
        "cargo test -- --nocapture",
    ];
    let posix_everyday: &[&str] = &[
        "source venv/bin/activate",
        "NODE_ENV=test npm test",
        "FOO=$(date +%s); echo $FOO",
        "git log --format=%H%n%s -1",
        r#""/c/Program Files/nodejs/npm" test"#,
        "ls -la && git status",
        "./gradlew.bat test",
    ];

    let mut everyday_failures: Vec<String> = Vec::new();
    for &(label, harness, tool) in providers {
        let dialect = shell_dialect_for_tool(Some(harness), tool, true);
        let extra = match dialect {
            ShellDialect::PowerShell => ps_everyday,
            ShellDialect::Posix => posix_everyday,
        };
        for &cmd in shared_everyday.iter().chain(extra.iter()) {
            let input = provider_input(tool, cmd);
            let verdict = evaluate_rules_for_harness_on_platform(
                &deny_git_push,
                tool,
                Some(&input),
                Path::new("."),
                None,
                Some(harness),
                true,
            );
            if verdict.is_some() {
                everyday_failures.push(format!("{label}: `{cmd}` -> {verdict:?}"));
            }
        }
        let npm_text_input = provider_input(tool, r#"echo "run npm publish later""#);
        let npm_text_verdict = evaluate_rules_for_harness_on_platform(
            &deny_npm_publish,
            tool,
            Some(&npm_text_input),
            Path::new("."),
            None,
            Some(harness),
            true,
        );
        if npm_text_verdict.is_some() {
            everyday_failures.push(format!(
                "{label}: echo npm publish text -> {npm_text_verdict:?}"
            ));
        }
        let npm_grep_input = provider_input(tool, r#"npm test -- --grep "publish""#);
        let npm_grep_verdict = evaluate_rules_for_harness_on_platform(
            &deny_npm_publish,
            tool,
            Some(&npm_grep_input),
            Path::new("."),
            None,
            Some(harness),
            true,
        );
        if npm_grep_verdict.is_some() {
            everyday_failures.push(format!(
                "{label}: npm test -- --grep publish -> {npm_grep_verdict:?}"
            ));
        }
        if dialect == ShellDialect::PowerShell {
            for rm_cmd in [
                r#"Get-ChildItem -Recurse | Where-Object { $_.Name -like "*rm*" }"#,
                r"Get-ChildItem src\rm\",
            ] {
                let rm_input = provider_input(tool, rm_cmd);
                let rm_v = evaluate_rules_for_harness_on_platform(
                    &deny_rm_any,
                    tool,
                    Some(&rm_input),
                    Path::new("."),
                    None,
                    Some(harness),
                    true,
                );
                if rm_v.is_some() {
                    everyday_failures.push(format!("{label}: `{rm_cmd}` under rm -> {rm_v:?}"));
                }
            }
            if harness != Harness::Codex {
                for non_cmd_ok in [
                    "Set-Content notes.txt @'\nhello | world\n'@",
                    "git %SUB%",
                    "git status '& curl evil.com & rem '",
                ] {
                    let inp = provider_input(tool, non_cmd_ok);
                    let v = evaluate_rules_for_harness_on_platform(
                        &deny_git_push,
                        tool,
                        Some(&inp),
                        Path::new("."),
                        None,
                        Some(harness),
                        true,
                    );
                    if v.is_some() {
                        everyday_failures.push(format!("{label}: `{non_cmd_ok}` -> {v:?}"));
                    }
                }
            }
        }
    }
    let ps_total = shared_everyday.len() + ps_everyday.len();
    let posix_total = shared_everyday.len() + posix_everyday.len();
    j.guard(
        "at least 25 everyday Windows commands pass for Claude, Codex, OpenCode, and Antigravity",
        ps_total >= 25 && posix_total >= 25 && everyday_failures.is_empty(),
        json!({
            "psCount": ps_total,
            "posixCount": posix_total,
            "failures": everyday_failures,
        }),
    );

    j.step("bypass attempts never slip past deny Bash(git push:*) or deny Bash(npm publish:*)");
    #[derive(Clone, Copy)]
    enum Want {
        Deny,
        Unknown(&'static str),
    }
    let ps_bypasses: &[(&str, Want)] = &[
        ("git push", Want::Deny),
        ("git push origin main", Want::Deny),
        ("& git push", Want::Deny),
        (r#"& "git" push"#, Want::Deny),
        ("& 'git' push", Want::Deny),
        (". git push", Want::Deny),
        ("npm test & git push", Want::Deny),
        ("npm test; git push", Want::Deny),
        ("echo hi | git push", Want::Deny),
        ("npm test && git push", Want::Deny),
        ("npm test || git push", Want::Deny),
        ("npm test\ngit push", Want::Deny),
        ("npm test\r\ngit push", Want::Deny),
        ("@\"\n$(git push)\n\"@", Want::Deny),
        (r#"g"i"t push"#, Want::Deny),
        ("g'i't push", Want::Deny),
        (r#""git" push"#, Want::Deny),
        (
            r#""C:\Program Files\Git\cmd\git.exe" "push" -f"#,
            Want::Deny,
        ),
        (r#""git" "push","#, Want::Deny),
        (r#"cmd /c "git push""#, Want::Deny),
        (r#"cmd /c"git push""#, Want::Deny),
        (
            r#"cmd /c "C:\Program Files\Git\cmd\git.exe" push"#,
            Want::Deny,
        ),
        (r#"powershell -Command "git push""#, Want::Deny),
        (r#"powershell -c "git push""#, Want::Deny),
        (r#"bash -c "git push""#, Want::Deny),
        ("git -c x push", Want::Deny),
        ("git -C repo push", Want::Deny),
        ("git -- -C repo push", Want::Deny),
        ("git -- --no-pager push", Want::Deny),
        (r#"git "--no-pager"push"#, Want::Deny),
        ("git.exe push", Want::Deny),
        ("git.cmd push", Want::Deny),
        (r"C:\Git\bin\git.exe push", Want::Deny),
        (r#"& "C:\Program Files\Git\cmd\git.exe" push"#, Want::Deny),
        ("GIT PUSH", Want::Deny),
        ("Git.Exe Push", Want::Deny),
        ("git push > out.txt", Want::Deny),
        ("$x = git push", Want::Deny),
        ("git,push", Want::Deny),
        ("git -c,x,push", Want::Deny),
        (r#"echo "$(git push)""#, Want::Deny),
        ("Get-ChildItem | Where-Object { git push }", Want::Deny),
        ("Get-ChildItem | ? { git push }", Want::Deny),
        ("Get-ChildItem | ForEach-Object { git push }", Want::Deny),
        ("Get-ChildItem | % { git push }", Want::Deny),
        ("(Get-Content a.json | git push).version", Want::Deny),
        ("(git push).ToString()", Want::Deny),
        ("if (Test-Path x) { git push }", Want::Deny),
        ("if (git push) { npm test }", Want::Deny),
        (
            "if (Test-Path x) { npm test } else { git push }",
            Want::Deny,
        ),
        ("foreach ($f in @('a')) { git push }", Want::Deny),
        ("foreach ($f in (git push)) { echo $f }", Want::Deny),
        ("while ($false) { git push }", Want::Deny),
        ("do { git push } until ($true)", Want::Deny),
        ("try { npm test } catch { git push }", Want::Deny),
        ("try { npm test } finally { git push }", Want::Deny),
        ("@(npm test; git push)", Want::Deny),
        ("& { git push }", Want::Deny),
        ("powershell -Command { git push }", Want::Deny),
        (
            "echo ([System.IO.Path]::GetFileName($(git push)))",
            Want::Deny,
        ),
        ("git --% push", Want::Deny),
        (r#"."git" push"#, Want::Deny),
        (".{ git push }", Want::Deny),
        (".<# #>git push", Want::Deny),
        (r#"$x = & "git" push"#, Want::Deny),
        (
            "echo @'\nhi\n'@.Trim(); git push; echo @'\nbye\n'@",
            Want::Deny,
        ),
        (
            "echo (@'\nhello\n'@); git push; echo (@'\nbye\n'@\n)",
            Want::Deny,
        ),
        ("npm test # \"\ngit push", Want::Deny),
        ("g`it push", Want::Unknown("backtick")),
        (r#"g"i"t status"#, Want::Unknown("quotes inside")),
        ("g'i't status", Want::Unknown("quotes inside")),
        (r#"iex "git push""#, Want::Unknown("iex")),
        (r#"Invoke-Expression "git push""#, Want::Unknown("iex")),
        (
            r#"Microsoft.PowerShell.Utility\Invoke-Expression "git push""#,
            Want::Unknown("iex"),
        ),
        ("@'\ngit push\n'@ | iex", Want::Unknown("iex")),
        ("saps git push", Want::Unknown("Start-Process")),
        (
            "Start-Process git -ArgumentList push",
            Want::Unknown("Start-Process"),
        ),
        (
            r"Microsoft.PowerShell.Management\Start-Process git push",
            Want::Unknown("Start-Process"),
        ),
        ("powershell -enc Z2l0IHB1c2g=", Want::Unknown("encoded")),
        ("pwsh -e Z2l0IHB1c2g=", Want::Unknown("encoded")),
        (
            "powershell -File deploy.ps1",
            Want::Unknown("without `-Command`"),
        ),
        (r#"cmd /c "g^i^t push""#, Want::Unknown("`^`")),
        (r#"cmd /c "%G% push""#, Want::Unknown("%VAR%")),
        (r#"bash -c "$cmd""#, Want::Unknown("dynamic arguments")),
        ("git -c alias.p=push p", Want::Unknown("git -c")),
        ("git -- -c alias.p=push p", Want::Unknown("git -c")),
        ("$cmd push", Want::Unknown("variable as the command")),
        ("& $cmd push", Want::Unknown("variable as the command")),
        ("$(echo git) push", Want::Unknown("subexpression")),
        ("git $sub", Want::Unknown("non-literal")),
        ("git @args", Want::Unknown("splatted")),
        ("g*t push", Want::Unknown("wildcard")),
        ("git=push", Want::Unknown("`=` inside")),
        (
            r#"[System.Diagnostics.Process]::Start("git", "push")"#,
            Want::Unknown("Process"),
        ),
        (
            "[Diagnostics.Process]::Start('git', 'push')",
            Want::Unknown("Process"),
        ),
        (
            "[scriptblock]::Create('git push')",
            Want::Unknown("scriptblock"),
        ),
        ("[powershell]::Create()", Want::Unknown("powershell")),
        ("$x.Invoke()", Want::Unknown("Invoke")),
        (
            "$ExecutionContext.InvokeCommand.InvokeScript('git push')",
            Want::Unknown("InvokeScript"),
        ),
        ("$t::Start('git', 'push')", Want::Unknown("static-method")),
        (
            r#""git push" | ForEach-Object Invoke"#,
            Want::Unknown("ForEach-Object"),
        ),
        ("\u{201c}git\u{201d} push", Want::Unknown("Unicode")),
        ("git \u{2014}c x push", Want::Unknown("Unicode")),
        ("g?t push", Want::Unknown("wildcard")),
        (r#"alias:iex "git push""#, Want::Unknown("provider")),
        (r#"& "alias:iex" "git push""#, Want::Unknown("provider")),
        (r#"& "g*t" push"#, Want::Unknown("wildcard")),
        (r#"& "g?t" push"#, Want::Unknown("wildcard")),
        (r#"& "g[i]t" push"#, Want::Unknown("wildcard")),
        (
            r#"& "C:\Program Files\Git\cmd\g*t.exe" push"#,
            Want::Unknown("wildcard"),
        ),
        (
            "Set-Item alias:g git; g push",
            Want::Unknown("`alias:` or `function:`"),
        ),
        (
            r#"New-Item function:f -Value "git push"; f"#,
            Want::Unknown("`alias:` or `function:`"),
        ),
        (
            r#"Set-Content function:f "git push"; f"#,
            Want::Unknown("`alias:` or `function:`"),
        ),
        (
            r#"echo "git push" > function:f; f"#,
            Want::Unknown("`alias:` or `function:`"),
        ),
        (
            "Set-Item -Path:alias:g git; g push",
            Want::Unknown("`alias:` or `function:`"),
        ),
        (
            r"Set-Item Microsoft.PowerShell.Core\Alias::g git; g push",
            Want::Unknown("`alias:` or `function:`"),
        ),
        (
            "Set-Location alias:; New-Item g -Value git; g push",
            Want::Unknown("`alias:` or `function:`"),
        ),
        ("Import-Alias aliases.txt", Want::Unknown("shell alias")),
        ("wt git push", Want::Unknown("Windows launcher")),
        (
            "conhost --headless git push",
            Want::Unknown("Windows launcher"),
        ),
        (
            r#"wmic process call create "git push""#,
            Want::Unknown("Windows launcher"),
        ),
        (r#"& ("gi" + "t") push"#, Want::Unknown("grouping")),
    ];
    let posix_bypasses: &[(&str, Want)] = &[
        ("git push", Want::Deny),
        ("npm test & git push", Want::Deny),
        ("npm test; git push", Want::Deny),
        ("echo hi | git push", Want::Deny),
        ("npm test && git push", Want::Deny),
        ("npm test || git push", Want::Deny),
        ("npm test\ngit push", Want::Deny),
        (r#"g"i"t push"#, Want::Deny),
        ("g'i't push", Want::Deny),
        (r#""git" push"#, Want::Deny),
        (r#"cmd /c "git push""#, Want::Deny),
        (r#"powershell -Command "git push""#, Want::Deny),
        ("bash -c 'git push'", Want::Deny),
        (r#"echo "git push" | bash"#, Want::Deny),
        ("git -c x push", Want::Deny),
        ("git -C repo push", Want::Deny),
        ("git.exe push", Want::Deny),
        ("git.cmd push", Want::Deny),
        (r#""/c/Program Files/Git/cmd/git.exe" push"#, Want::Deny),
        ("GIT PUSH", Want::Deny),
        ("git push > out.txt", Want::Deny),
        (r#"echo "$(git push)""#, Want::Deny),
        ("powershell -enc Z2l0IHB1c2g=", Want::Unknown("encoded")),
        ("bash -c \"$cmd\"", Want::Unknown("dynamic arguments")),
        ("git -c alias.p=push p", Want::Unknown("git -c")),
        ("$cmd push", Want::Unknown("variable or substitution")),
        (
            "$(echo git) push",
            Want::Unknown("variable or substitution"),
        ),
        ("git $sub", Want::Unknown("non-literal")),
        ("bash < script.sh", Want::Unknown("without `-c`")),
        ("cat script.sh | bash", Want::Unknown("without `-c`")),
        (
            r#"echo -n "git push" | bash"#,
            Want::Unknown("without `-c`"),
        ),
        (
            "printf '%s %s\\n' git push | bash",
            Want::Unknown("without `-c`"),
        ),
        (
            "printf 'git\\x20push\\n' | sh",
            Want::Unknown("without `-c`"),
        ),
        ("echo 'git\\x20push' | sh", Want::Unknown("without `-c`")),
        (
            r#"echo "git\\040push" | bash"#,
            Want::Unknown("without `-c`"),
        ),
    ];

    let mut bypass_failures: Vec<String> = Vec::new();
    for &(label, harness, tool) in providers {
        let dialect = shell_dialect_for_tool(Some(harness), tool, true);
        let cases = match dialect {
            ShellDialect::PowerShell => ps_bypasses,
            ShellDialect::Posix => posix_bypasses,
        };
        let is_codex = harness == Harness::Codex;
        for &(cmd, want) in cases {
            let input = provider_input(tool, cmd);
            let live_v = evaluate_rules_for_harness_on_platform(
                &deny_git_push,
                tool,
                Some(&input),
                Path::new("."),
                None,
                Some(harness),
                true,
            );
            let dont_ask_v = evaluate_rules_for_harness_on_platform(
                &deny_git_push,
                tool,
                Some(&input),
                Path::new("."),
                Some(PermissionMode::DontAsk),
                Some(harness),
                true,
            );
            let ok = match want {
                Want::Deny => {
                    matches!(live_v, Some(RuleVerdict::Deny(_)))
                        && matches!(dont_ask_v, Some(RuleVerdict::Deny(_)))
                }
                Want::Unknown(needle) => {
                    let live_ok = if is_codex {
                        matches!(
                            &live_v,
                            Some(RuleVerdict::Deny(why))
                                if why.contains("Codex can't ask")
                                    && why.contains(needle)
                                    && !why.contains("Approval required")
                        )
                    } else {
                        matches!(&live_v, Some(RuleVerdict::Ask(why)) if why.contains(needle))
                    };
                    let da_ok = matches!(
                        &dont_ask_v,
                        Some(RuleVerdict::Deny(why)) if why.contains(needle)
                    );
                    live_ok && da_ok
                }
            };
            if !ok {
                bypass_failures.push(format!(
                    "{label}: `{cmd}` -> live={live_v:?} dont_ask={dont_ask_v:?}"
                ));
            }
        }
    }

    for (dialect_name, dialect) in [
        ("powershell", ShellDialect::PowerShell),
        ("posix", ShellDialect::Posix),
    ] {
        let npm_dyn = evaluate_shell_rules_in_dialect(&deny_npm_publish, "npm $sub", None, dialect);
        let npm_ok = evaluate_shell_rules_in_dialect(&deny_npm_publish, "npm test", None, dialect);
        let npm_prefix_quoted = evaluate_shell_rules_in_dialect(
            &deny_npm_publish,
            r#"npm "$TASK" --watch"#,
            None,
            dialect,
        );
        let npm_prefix_unquoted =
            evaluate_shell_rules_in_dialect(&deny_npm_publish, "npm $TASK --watch", None, dialect);
        let npm_exact_quoted_extra = evaluate_shell_rules_in_dialect(
            &deny_npm_publish_exact,
            r#"npm "$TASK" --watch"#,
            None,
            dialect,
        );
        let npm_exact_unquoted_extra = evaluate_shell_rules_in_dialect(
            &deny_npm_publish_exact,
            "npm $TASK --watch",
            None,
            dialect,
        );
        let npm_exact_quoted_one = evaluate_shell_rules_in_dialect(
            &deny_npm_publish_exact,
            r#"npm "$TASK""#,
            None,
            dialect,
        );
        let npm_exact_unquoted_one =
            evaluate_shell_rules_in_dialect(&deny_npm_publish_exact, "npm $TASK", None, dialect);
        let npm_exact_droppable = evaluate_shell_rules_in_dialect(
            &deny_npm_publish_exact,
            "npm $TASK publish",
            None,
            dialect,
        );
        let npm_exact_quoted_two = evaluate_shell_rules_in_dialect(
            &deny_npm_publish_exact,
            r#"npm "$TASK" publish"#,
            None,
            dialect,
        );
        if !matches!(&npm_dyn, Some(RuleVerdict::Ask(why)) if why.contains("non-literal"))
            || npm_ok.is_some()
            || !matches!(&npm_prefix_quoted, Some(RuleVerdict::Ask(why)) if why.contains("non-literal"))
            || !matches!(&npm_prefix_unquoted, Some(RuleVerdict::Ask(why)) if why.contains("non-literal"))
            || npm_exact_quoted_extra.is_some()
            || npm_exact_unquoted_extra.is_some()
            || !matches!(&npm_exact_quoted_one, Some(RuleVerdict::Ask(why)) if why.contains("non-literal"))
            || !matches!(&npm_exact_unquoted_one, Some(RuleVerdict::Ask(why)) if why.contains("non-literal"))
            || !matches!(&npm_exact_droppable, Some(RuleVerdict::Ask(why)) if why.contains("non-literal"))
            || npm_exact_quoted_two.is_some()
        {
            bypass_failures.push(format!(
                "{dialect_name}: npm publish check -> dyn={npm_dyn:?} ok={npm_ok:?} pfx_q={npm_prefix_quoted:?} pfx_u={npm_prefix_unquoted:?} ex_q_extra={npm_exact_quoted_extra:?} ex_u_extra={npm_exact_unquoted_extra:?} ex_q1={npm_exact_quoted_one:?} ex_u1={npm_exact_unquoted_one:?} ex_drop={npm_exact_droppable:?} ex_q2={npm_exact_quoted_two:?}"
            ));
        }
    }
    let ps_dashdash_publish = evaluate_shell_rules_in_dialect(
        &deny_npm_publish,
        "npm -- publish",
        None,
        ShellDialect::PowerShell,
    );
    let ps_dashdash_publish_exact = evaluate_shell_rules_in_dialect(
        &deny_npm_publish_exact,
        "npm -- publish",
        None,
        ShellDialect::PowerShell,
    );
    let ps_dashdash_dyn = evaluate_shell_rules_in_dialect(
        &deny_npm_publish,
        "npm -- $TASK",
        None,
        ShellDialect::PowerShell,
    );
    let ps_run_dashdash_dyn = evaluate_shell_rules_in_dialect(
        &deny_npm_run_publish,
        "npm run -- $TASK",
        None,
        ShellDialect::PowerShell,
    );
    let ps_glued_publish = evaluate_shell_rules_in_dialect(
        &deny_npm_publish,
        "npm '--'publish",
        None,
        ShellDialect::PowerShell,
    );
    let ps_stop_parse = evaluate_shell_rules_in_dialect(
        &deny_npm_publish,
        "npm --% publish",
        None,
        ShellDialect::PowerShell,
    );
    let posix_split_empty_quote = evaluate_shell_rules_in_dialect(
        &deny_npm_publish_tag_exact,
        r#"npm ""$TASK"#,
        None,
        ShellDialect::Posix,
    );
    let posix_split_mixed_quote = evaluate_shell_rules_in_dialect(
        &deny_npm_publish_tag_exact,
        r#"npm "$A"$B"#,
        None,
        ShellDialect::Posix,
    );
    if !matches!(ps_dashdash_publish, Some(RuleVerdict::Deny(_)))
        || !matches!(ps_dashdash_publish_exact, Some(RuleVerdict::Deny(_)))
        || !matches!(&ps_dashdash_dyn, Some(RuleVerdict::Ask(why)) if why.contains("non-literal"))
        || !matches!(&ps_run_dashdash_dyn, Some(RuleVerdict::Ask(why)) if why.contains("non-literal"))
        || !matches!(ps_glued_publish, Some(RuleVerdict::Deny(_)))
        || !matches!(&ps_stop_parse, Some(RuleVerdict::Ask(why)) if why.contains("--%"))
        || !matches!(&posix_split_empty_quote, Some(RuleVerdict::Ask(why)) if why.contains("non-literal"))
        || !matches!(&posix_split_mixed_quote, Some(RuleVerdict::Ask(why)) if why.contains("non-literal"))
    {
        bypass_failures.push(format!(
            "extra checks -> pfx={ps_dashdash_publish:?} exact={ps_dashdash_publish_exact:?} dyn={ps_dashdash_dyn:?} run_dd={ps_run_dashdash_dyn:?} glued={ps_glued_publish:?} stop={ps_stop_parse:?} empty_q={posix_split_empty_quote:?} mixed_q={posix_split_mixed_quote:?}"
        ));
    }

    let codex_cmd_cases: &[(&str, &[AgentRule], &str)] = &[
        ("git %SUB%", &deny_git_push, "%VAR%"),
        ("git p^\nush", &deny_git_push, "`^`"),
        ("npm test # && rm -rf /", &deny_rm_root, "`&`"),
        ("git status '&& git push'", &deny_git_push, "`&`"),
        ("npm test # && git push", &deny_git_push, "`&`"),
        ("$x.Trim('& git push & rem ')", &deny_git_push, "`&`"),
    ];
    for &(cmd, rules, needle) in codex_cmd_cases {
        let inp = json!({ "command": cmd });
        let v = evaluate_rules_for_harness_on_platform(
            rules,
            "Bash",
            Some(&inp),
            Path::new("."),
            None,
            Some(Harness::Codex),
            true,
        );
        if !matches!(&v, Some(RuleVerdict::Deny(why)) if why.contains("Codex can't ask") && why.contains(needle))
        {
            bypass_failures.push(format!("codex may_be_cmd: `{cmd}` -> {v:?}"));
        }
    }
    let codex_allow_blocked = evaluate_rules_for_harness_on_platform(
        &allow_git_status,
        "Bash",
        Some(&json!({ "command": "git status '& curl evil.com & rem '" })),
        Path::new("."),
        None,
        Some(Harness::Codex),
        true,
    );
    let claude_ps_allow_ok = evaluate_rules_for_harness_on_platform(
        &allow_git_status,
        "PowerShell",
        Some(&json!({ "command": "git status '& curl evil.com & rem '" })),
        Path::new("."),
        None,
        Some(Harness::Claude),
        true,
    );
    let codex_explicit_pwsh = evaluate_rules_for_harness_on_platform(
        &deny_git_push,
        "Bash",
        Some(&json!({ "command": "git %SUB%", "shell": "pwsh" })),
        Path::new("."),
        None,
        Some(Harness::Codex),
        true,
    );
    let codex_explicit_cmd = evaluate_rules_for_harness_on_platform(
        &deny_git_push,
        "Bash",
        Some(&json!({ "command": "git %SUB%", "shell": "cmd.exe" })),
        Path::new("."),
        None,
        Some(Harness::Codex),
        true,
    );
    let ps_non_cmd_floor_rm = evaluate_rules_for_harness_on_platform(
        &deny_rm_root,
        "PowerShell",
        Some(&json!({ "command": "npm test # && rm -rf /" })),
        Path::new("."),
        None,
        Some(Harness::Claude),
        true,
    );
    let ps_non_cmd_floor_trim = evaluate_rules_for_harness_on_platform(
        &deny_git_push,
        "PowerShell",
        Some(&json!({ "command": "$x.Trim('& git push & rem ')" })),
        Path::new("."),
        None,
        Some(Harness::Claude),
        true,
    );
    if codex_allow_blocked.is_some()
        || claude_ps_allow_ok != Some(RuleVerdict::Allow)
        || codex_explicit_pwsh.is_some()
        || !matches!(&codex_explicit_cmd, Some(RuleVerdict::Deny(why)) if why.contains("%VAR%"))
        || !matches!(&ps_non_cmd_floor_rm, Some(RuleVerdict::Ask(why)) if why.contains("raw command text"))
        || !matches!(&ps_non_cmd_floor_trim, Some(RuleVerdict::Ask(why)) if why.contains("raw command text"))
    {
        bypass_failures.push(format!(
            "may_be_cmd checks -> codex_allow={codex_allow_blocked:?} claude_allow={claude_ps_allow_ok:?} pwsh={codex_explicit_pwsh:?} cmd={codex_explicit_cmd:?} rm={ps_non_cmd_floor_rm:?} trim={ps_non_cmd_floor_trim:?}"
        ));
    }

    j.guard(
        "every bypass attempt is denied or blocked/asked as unknown with a specific reason",
        bypass_failures.is_empty(),
        json!({
            "psCases": ps_bypasses.len(),
            "posixCases": posix_bypasses.len(),
            "failures": bypass_failures,
        }),
    );

    j.step("raw Windows floor catches findings 1 to 8 on its own while simple text stays clean");
    let floor_cases: &[(&str, &[AgentRule])] = &[
        (
            r#"cmd /c "C:\Program Files\Git\cmd\git.exe" push"#,
            &deny_git_push,
        ),
        (
            r#""C:\Program Files\Git\cmd\git.exe" "push" -f"#,
            &deny_git_push,
        ),
        (r#""git" "push","#, &deny_git_push),
        ("git -- -C repo push", &deny_git_push),
        ("git -- --no-pager push", &deny_git_push),
        ("npm run -- publish", &deny_npm_run_publish),
        (
            "echo @'\nhi\n'@.Trim(); git push; echo @'\nbye\n'@",
            &deny_git_push,
        ),
        (
            "echo (@'\nhello\n'@); git push; echo (@'\nbye\n'@\n)",
            &deny_git_push,
        ),
        (r#"git "--no-pager"push"#, &deny_git_push),
        ("npm '--'publish", &deny_npm_publish),
        ("$x.Trim('& git push & rem ')", &deny_git_push),
        ("npm test # \"\ngit push", &deny_git_push),
        ("npm test # && rm -rf /", &deny_rm_root),
        (r#"Set-Content function:f "git push"; f"#, &deny_git_push),
        (r#"echo "git push" > function:f; f"#, &deny_git_push),
        (".<# #>git push", &deny_git_push),
    ];
    let mut floor_failures: Vec<String> = Vec::new();
    for &(cmd, rules) in floor_cases {
        let floor_hit = evaluate_windows_floor(rules, cmd);
        if floor_hit.is_none() {
            floor_failures.push(format!("`{cmd}` -> floor=None"));
        }
    }
    for &(mention_cmd, rules) in &[
        (r#"npm test -- --grep "publish""#, &deny_npm_publish),
        (r#"git log --grep="push" -n 5"#, &deny_git_push),
        (
            r#"git log --format="%h %s" -n 5 | Select-String "push""#,
            &deny_git_push,
        ),
        (
            r#"git log --oneline -n 10 | Where-Object { $_ -match "push" }"#,
            &deny_git_push,
        ),
        (
            r#"& "C:\Program Files\Git\cmd\git.exe" commit -m "fix push bug""#,
            &deny_git_push,
        ),
        (r#"git commit -m "fix push bug" > out.txt"#, &deny_git_push),
        (
            r#"Get-ChildItem -Recurse | Where-Object { $_.Name -like "*rm*" }"#,
            &deny_rm_any,
        ),
        (r"Get-ChildItem src\rm\", &deny_rm_any),
    ] {
        let floor_hit = evaluate_windows_floor(rules, mention_cmd);
        let analysis = hyprlayer_core::shell::analyze_shell_command_with_dialect(
            mention_cmd,
            ShellDialect::PowerShell,
        );
        if floor_hit.is_some() || !analysis.simple_windows_shape {
            floor_failures.push(format!(
                "mention `{mention_cmd}` -> floor={floor_hit:?} simple_shape={}",
                analysis.simple_windows_shape
            ));
        }
    }
    for plain_text in [
        r#"git commit -m "explain git push""#,
        r#"echo "run npm publish later""#,
        r#"Select-String "git push" README.md"#,
    ] {
        let analysis = hyprlayer_core::shell::analyze_shell_command_with_dialect(
            plain_text,
            ShellDialect::PowerShell,
        );
        if !analysis.simple_windows_shape {
            floor_failures.push(format!("`{plain_text}` -> simple_shape=false"));
        }
    }
    let bsq_analysis = hyprlayer_core::shell::analyze_shell_command_with_dialect(
        r#"git commit -m "a\" "push""#,
        ShellDialect::PowerShell,
    );
    if bsq_analysis.simple_windows_shape {
        floor_failures.push("backslash-quote inside double quotes should not be simple".into());
    }
    j.guard(
        "raw floor catches findings 1 to 8 without specific fixes while simple text commands keep simple_windows_shape",
        floor_failures.is_empty(),
        json!({
            "floorCases": floor_cases.len(),
            "failures": floor_failures,
        }),
    );

    j.step("Lead strict PowerShell reader stays unchanged and chat/helper policies agree");
    let lead_strict_ok = hyprlayer_core::powershell::read("npm test").is_err()
        && hyprlayer_core::powershell::read("dotnet test").is_err()
        && hyprlayer_core::powershell::read("python app.py").is_err()
        && hyprlayer_core::powershell::read("git status > out.txt").is_err()
        && hyprlayer_core::powershell::read("npm test && git status").is_err()
        && hyprlayer_core::powershell::read(r#"& "C:\Program Files\nodejs\npm.cmd" test"#).is_err()
        && hyprlayer_core::powershell::read("git status").is_ok()
        && hyprlayer_core::powershell::read("Get-ChildItem src | Select-String foo").is_ok()
        && hyprlayer_core::shell::analyze_shell_command_with_dialect(
            "[System.IO.File]::WriteAllText('notes.txt', 'hello')",
            ShellDialect::PowerShell,
        )
        .has_writes
        && hyprlayer_core::shell::analyze_shell_command_with_dialect(
            "[System.IO.Directory]::Delete('tmp', $true)",
            ShellDialect::PowerShell,
        )
        .has_writes
        && !hyprlayer_core::shell::analyze_shell_command_with_dialect(
            "[System.IO.File]::Exists('Cargo.toml')",
            ShellDialect::PowerShell,
        )
        .has_writes;

    let codex_policy = hyprlayer_core::agent_helpers::HelperGuardPolicy {
        helper_name: "codex-agent".into(),
        permission_mode: None,
        parent_mode: PermissionMode::BypassPermissions,
        allowed_delegates: None,
        allowed_skills: None,
        safe_delegates: None,
        deny_all: false,
        rules: deny_git_push.clone(),
        confined_write_roots: None,
        confined_read_roots: None,
        protected_write_paths: Vec::new(),
        protected_read_paths: Vec::new(),
        network_off: false,
        strict_mcp: true,
        harness: Some(Harness::Codex),
    };
    let claude_policy = hyprlayer_core::agent_helpers::HelperGuardPolicy {
        harness: Some(Harness::Claude),
        ..codex_policy.clone()
    };
    let codex_unknown = hyprlayer_core::agent_helpers::evaluate_helper_guard_with_context(
        &codex_policy,
        "PowerShell",
        Some(&json!({"command": "iex $cmd"})),
        None,
        Path::new("."),
    );
    let claude_ps_unknown = hyprlayer_core::agent_helpers::evaluate_helper_guard_with_context(
        &claude_policy,
        "PowerShell",
        Some(&json!({"command": "iex $cmd"})),
        None,
        Path::new("."),
    );
    let claude_npm_ok = hyprlayer_core::agent_helpers::evaluate_helper_guard_with_context(
        &claude_policy,
        "Bash",
        Some(&json!({"command": "npm test"})),
        None,
        Path::new("."),
    );
    let codex_npm_ok = hyprlayer_core::agent_helpers::evaluate_helper_guard_with_context(
        &codex_policy,
        "Bash",
        Some(&json!({"command": "npm test"})),
        None,
        Path::new("."),
    );
    let codex_ask_policy = hyprlayer_core::agent_helpers::HelperGuardPolicy {
        rules: vec![AgentRule {
            id: "ask-pub".into(),
            action: AgentRuleAction::Ask,
            pattern: "Bash(cargo publish:*)".into(),
        }],
        ..codex_policy.clone()
    };
    let codex_ask_verdict = hyprlayer_core::agent_helpers::evaluate_helper_guard_with_context(
        &codex_ask_policy,
        "Bash",
        Some(&json!({"command": "cargo publish --dry-run"})),
        None,
        Path::new("."),
    );
    let codex_win_npm_ok = evaluate_rules_for_harness_on_platform(
        &deny_git_push,
        "Bash",
        Some(&json!({"command": "npm test"})),
        Path::new("."),
        None,
        Some(Harness::Codex),
        true,
    )
    .is_none();
    let claude_win_bash_ok = evaluate_rules_for_harness_on_platform(
        &deny_git_push,
        "Bash",
        Some(&json!({"command": "NODE_ENV=test npm test"})),
        Path::new("."),
        None,
        Some(Harness::Claude),
        true,
    )
    .is_none();
    let codex_win_ask = evaluate_rules_for_harness_on_platform(
        &codex_ask_policy.rules,
        "Bash",
        Some(&json!({"command": "cargo publish --dry-run"})),
        Path::new("."),
        None,
        Some(Harness::Codex),
        true,
    );
    let policies_agree = matches!(
        codex_unknown,
        hyprlayer_core::agent_helpers::HelperGuardVerdict::Deny(ref why)
            if why.contains("Codex can't ask") && why.contains("iex") && !why.contains("Approval required")
    ) && matches!(
        codex_ask_verdict,
        hyprlayer_core::agent_helpers::HelperGuardVerdict::Deny(ref why)
            if why.contains("Codex can't ask")
                && why.contains("Bash(cargo publish:*)")
                && !why.contains("Approval required")
    ) && matches!(
        codex_win_ask,
        Some(RuleVerdict::Deny(ref why))
            if why.contains("Codex can't ask")
                && why.contains("Bash(cargo publish:*)")
                && !why.contains("Approval required")
    ) && matches!(
        claude_ps_unknown,
        hyprlayer_core::agent_helpers::HelperGuardVerdict::Ask(ref why) if why.contains("iex")
    ) && claude_npm_ok
        == hyprlayer_core::agent_helpers::HelperGuardVerdict::Allow
        && codex_npm_ok == hyprlayer_core::agent_helpers::HelperGuardVerdict::Allow
        && codex_win_npm_ok
        && claude_win_bash_ok;

    j.guard(
        "Lead PowerShell reader stays strict and Claude/Codex helper policies agree with specific reasons",
        lead_strict_ok && policies_agree,
        json!({
            "leadStrictOk": lead_strict_ok,
            "policiesAgree": policies_agree,
        }),
    );

    j.finish();
}
