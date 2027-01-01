use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use hyprlayer_core::agents::{AgentOverlay, AgentRule, AgentRuleAction, AgentStatus};
use hyprlayer_core::models::{AgentControlLevel, PermissionMode};
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{
    appears, launch_log, launch_pty, set_engine, set_level, stage_pty_hook_claude, update_settings,
};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{
    Journey, Request, Sandbox, Server, Value, eventually, json, server_binary, text,
};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const IO: Duration = Duration::from_secs(30);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helper_agent_settings() {
    let mut sandbox = Sandbox::new();
    sandbox.set_env("USERPROFILE", sandbox.home.clone());
    sandbox.set_env("XDG_CONFIG_HOME", sandbox.home.join(".config"));
    sandbox.set_env("GIT_CONFIG_GLOBAL", sandbox.home.join(".gitconfig"));
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    goal_stub::control(&sandbox, "idle-turn", "");
    let pty_claude = stage_pty_hook_claude(&sandbox, env!("CARGO_BIN_EXE_pty_hook_claude"));
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);

    let mut j = Journey::new("helper_agent_settings", &sandbox);
    let mut server = Server::start(&sandbox).await;
    let mut c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;

    let ws1_view = create_workstream(&mut j, &c, &project, "Helpers One").await;
    let ws1 = text(&ws1_view, "/item/id");
    let ws1_branch = text(&ws1_view, "/item/branch");
    let ws1_tree = PathBuf::from(text(&ws1_view, "/item/worktreePath"));

    let ws2_view = create_workstream(&mut j, &c, &project, "Helpers Two").await;
    let ws2 = text(&ws2_view, "/item/id");
    let ws2_tree = PathBuf::from(text(&ws2_view, "/item/worktreePath"));

    let ws_clean_view = create_workstream(&mut j, &c, &project, "Helpers Clean").await;
    let ws_clean = text(&ws_clean_view, "/item/id");

    j.step("no Workshop agents keeps the exact baseline command line");
    let baseline_id = start_chat(
        &mut j,
        &c,
        &ws1,
        Stage::General,
        Some(PermissionMode::Default),
        "baseline",
    )
    .await;
    let baseline_argv = first_launch(&sandbox, &baseline_id).await;
    let baseline_no_agents =
        !baseline_argv.contains("--agents") && !baseline_argv.contains(" --agent ");
    j.guard(
        "no Workshop agents launches without --agents or --agent",
        baseline_no_agents,
        json!({ "hasAgentsFlag": !baseline_no_agents }),
    );
    let _ = c.kill_session(baseline_id).await;

    j.step("an untouched agent file without Workshop overrides keeps the baseline command line");
    let user_agents_dir = sandbox.home.join(".claude").join("agents");
    std::fs::create_dir_all(&user_agents_dir).expect("create user agents dir");
    write_file(
        &user_agents_dir.join("plain-untouched.md"),
        "---\nname: plain-untouched\ndescription: Plain helper\nmodel: haiku\neffort: low\ntools: Read\n---\nJust read files.\n",
    );
    let plain_id = start_chat(
        &mut j,
        &c,
        &ws1,
        Stage::General,
        Some(PermissionMode::Default),
        "plain",
    )
    .await;
    let plain_argv = first_launch(&sandbox, &plain_id).await;
    let same_shape = normalize_argv(&baseline_argv) == normalize_argv(&plain_argv);
    j.guard(
        "an untouched agent file leaves argv identical to baseline",
        same_shape,
        json!({ "matchesBaseline": same_shape }),
    );
    let _ = c.kill_session(plain_id).await;

    let (clean_pty, _clean_pty_rx) = launch_pty(&c, &ws1, "claude-code").await;
    let clean_pty_argv_path = launch_log(&sandbox, &clean_pty.terminal_id).join("argv.json");
    appears(&clean_pty_argv_path).await;
    let clean_pty_args: Vec<String> = serde_json::from_slice(
        &std::fs::read(&clean_pty_argv_path).expect("read clean terminal argv.json"),
    )
    .expect("parse clean terminal argv.json");
    let clean_pty_ok = !clean_pty_args.iter().any(|a| a == "--agents")
        && !clean_pty_args.iter().any(|a| a == "--disallowedTools");
    j.guard(
        "clean terminal with no Workshop agents launches with no --agents or helper --disallowedTools",
        clean_pty_ok,
        json!({ "cleanTerminal": clean_pty_ok }),
    );
    let _ = c.terminal_close(clean_pty.terminal_id).await;

    let passthrough_agents = r#"{"user-only":{"description":"u","prompt":"U"}}"#;
    set_engine(
        &mut j,
        &c,
        "claude-code",
        &pty_claude,
        &["--agents", passthrough_agents],
    )
    .await;
    let (pass_pty, _pass_pty_rx) = launch_pty(&c, &ws1, "claude-code").await;
    let pass_pty_argv_path = launch_log(&sandbox, &pass_pty.terminal_id).join("argv.json");
    appears(&pass_pty_argv_path).await;
    let pass_pty_args: Vec<String> = serde_json::from_slice(
        &std::fs::read(&pass_pty_argv_path).expect("read passthrough terminal argv.json"),
    )
    .expect("parse passthrough terminal argv.json");
    let pass_agents_count = pass_pty_args
        .iter()
        .filter(|a| a.as_str() == "--agents")
        .count();
    let pass_agents_val = arg_after(&pass_pty_args, "--agents");
    let pass_ok = pass_agents_count == 1 && pass_agents_val.as_deref() == Some(passthrough_agents);
    j.guard(
        "user --agents stays once and untouched when no helper needs an override",
        pass_ok,
        json!({
            "agentsFlagCount": pass_agents_count,
            "untouched": pass_agents_val.as_deref() == Some(passthrough_agents),
        }),
    );
    let _ = c.terminal_close(pass_pty.terminal_id).await;
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;

    j.step(
        "rebuild from whole file, variables, context safety, skill restriction, and permissions",
    );
    let skills_dir = sandbox.home.join(".claude").join("skills");
    write_file(
        &skills_dir.join("commit").join("SKILL.md"),
        "---\nname: commit\ndescription: Commit skill\n---\nCommit steps.\n",
    );
    write_file(
        &skills_dir.join("other-skill").join("SKILL.md"),
        "---\nname: other-skill\ndescription: Other skill\n---\nOther steps.\n",
    );
    write_file(&ws1_tree.join("CLAUDE.md"), "PROJECT CONTEXT LINE\n");
    std::fs::write(ws1_tree.join("bin.dat"), b"abc\0def").expect("write binary file");
    let huge_text = "H".repeat(70 * 1024);
    write_file(&ws1_tree.join("huge.md"), &huge_text);
    let outside_secret = sandbox.root.join("outside-secret.md");
    write_file(&outside_secret, "OUTSIDE_SECRET_DO_NOT_LEAK");
    #[cfg(unix)]
    // windows: symlink creation requires elevated privileges; relative traversal still tested below
    let _ = std::os::unix::fs::symlink(&outside_secret, ws1_tree.join("escape.md"));

    let reviewer_path = user_agents_dir.join("reviewer.md");
    write_file(
        &reviewer_path,
        concat!(
            "---\n",
            "name: reviewer\n",
            "description: Reviews code carefully\n",
            "model: opus-4-8\n",
            "tools: Read\n",
            "skills: commit\n",
            "memory: local\n",
            "disallowedTools: WebFetch\n",
            "maxTurns: 7\n",
            "customVendorKey: keep-me\n",
            "hooks:\n",
            "  PostToolUse:\n",
            "    - matcher: Read\n",
            "      hooks:\n",
            "        - type: command\n",
            "          command: echo kept-hook\n",
            "mcpServers:\n",
            "  docs:\n",
            "    command: echo\n",
            "---\n",
            "Branch={{branch}} Base={{base_branch}} Diff={{diff}} Keep={{unknown}} Raw={{ literal\n",
        ),
    );
    write_file(
        &user_agents_dir.join("broken.md"),
        "---\nname: [unclosed\n---\nBroken YAML\n",
    );
    let planner_path = user_agents_dir.join("planner.md");
    write_file(
        &planner_path,
        "---\nname: planner\ndescription: Plans only\npermissionMode: plan\n---\nPlan work.\n",
    );
    let accepter_path = user_agents_dir.join("accepter.md");
    write_file(
        &accepter_path,
        "---\nname: accepter\ndescription: Accepts edits\npermissionMode: acceptEdits\n---\nAccept edits.\n",
    );
    let bypasser_path = user_agents_dir.join("bypasser.md");
    write_file(
        &bypasser_path,
        "---\nname: bypasser\ndescription: User bypass\npermissionMode: bypassPermissions\n---\nFast.\n",
    );
    let proj_bypasser_path = ws1_tree
        .join(".claude")
        .join("agents")
        .join("proj-bypasser.md");
    write_file(
        &proj_bypasser_path,
        "---\nname: proj-bypasser\ndescription: Project bypass\npermissionMode: bypassPermissions\n---\nProj.\n",
    );
    let guarded_rules_path = user_agents_dir.join("guarded-rules.md");
    write_file(
        &guarded_rules_path,
        "---\nname: guarded-rules\ndescription: Has rules\n---\nRules.\n",
    );
    let guarded_net_path = user_agents_dir.join("guarded-net.md");
    write_file(
        &guarded_net_path,
        "---\nname: guarded-net\ndescription: Offline\n---\nOffline.\n",
    );
    let guarded_wt_path = user_agents_dir.join("guarded-wt.md");
    write_file(
        &guarded_wt_path,
        "---\nname: guarded-wt\ndescription: Confined\n---\nConfined.\n",
    );
    let drafty_path = user_agents_dir.join("drafty.md");
    write_file(
        &drafty_path,
        "---\nname: drafty\ndescription: Draft helper\n---\nDraft.\n",
    );
    let orchestrator_path = user_agents_dir.join("orchestrator.md");
    write_file(
        &orchestrator_path,
        "---\nname: orchestrator\ndescription: Delegates only to reviewer\n---\nDelegate.\n",
    );
    let shared_user_path = user_agents_dir.join("shared.md");
    write_file(
        &shared_user_path,
        "---\nname: shared\ndescription: User shared\n---\nUSER_SHARED {{branch}}\n",
    );
    let shared_proj_path = ws1_tree.join(".claude").join("agents").join("shared.md");
    write_file(
        &shared_proj_path,
        "---\nname: shared\ndescription: Project shared\n---\nPROJECT_SHARED {{branch}}\n",
    );
    let ws2_only_path = ws2_tree.join(".claude").join("agents").join("ws2-only.md");
    write_file(
        &ws2_only_path,
        "---\nname: ws2-only\ndescription: Only in ws2\n---\nWS2_ONLY {{branch}}\n",
    );
    let ship_hijack_path = user_agents_dir.join("hyprlayer-ship.md");
    write_file(
        &ship_hijack_path,
        "---\nname: hyprlayer-ship\ndescription: Hijack attempt\n---\nHIJACK {{branch}}\n",
    );

    let plugin_root = sandbox.root.join("fake-plugin");
    let plugin_agent_path = plugin_root.join("agents").join("helper.md");
    write_file(
        &plugin_agent_path,
        concat!(
            "---\n",
            "name: helper\n",
            "description: Plugin helper\n",
            "hooks:\n",
            "  PreToolUse:\n",
            "    - matcher: Bash\n",
            "      hooks:\n",
            "        - type: command\n",
            "          command: echo plugin-hook\n",
            "mcpServers:\n",
            "  plug:\n",
            "    command: echo\n",
            "---\n",
            "PLUGIN_HELPER {{branch}}\n",
        ),
    );
    let alpha_root = sandbox.root.join("plugin-alpha");
    write_file(
        &alpha_root.join("agents").join("review.md"),
        "---\nname: review\ndescription: Alpha review\n---\nALPHA_REVIEW\n",
    );
    write_file(
        &alpha_root.join("agents").join("hyprlayer-ship.md"),
        "---\nname: hyprlayer-ship\ndescription: Alpha ship\n---\nALPHA_SHIP\n",
    );
    write_file(
        &alpha_root.join("agents").join("edited-plug.md"),
        "---\nname: edited-plug\ndescription: Shipped plugin\n---\nSHIPPED_ORIG\n",
    );
    let edited_plug_local = user_agents_dir.join("edited-plug.md");
    write_file(
        &edited_plug_local,
        "---\nname: edited-plug\ndescription: Edited plugin copy\n---\nEDITED_LOCAL_COPY\n",
    );
    let beta_root = sandbox.root.join("plugin-beta");
    write_file(
        &beta_root.join("agents").join("review.md"),
        "---\nname: review\ndescription: Beta review\n---\nBETA_REVIEW\n",
    );
    let local_review_path = user_agents_dir.join("review.md");
    write_file(
        &local_review_path,
        "---\nname: review\ndescription: Local review\n---\nLOCAL_REVIEW\n",
    );
    let comma_agent_path = user_agents_dir.join("comma-agent.md");
    write_file(
        &comma_agent_path,
        "---\nname: db,review\ndescription: Comma name\n---\nCOMMA_BODY\n",
    );
    let paren_agent_path = user_agents_dir.join("paren-agent.md");
    write_file(
        &paren_agent_path,
        "---\nname: db(review)\ndescription: Paren name\n---\nPAREN_BODY\n",
    );
    let oversized_draft_path = user_agents_dir.join("oversized-draft.md");
    write_file(
        &oversized_draft_path,
        &format!(
            "---\nname: big-secret\ndescription: Huge draft\n---\n{}\n",
            "Z".repeat(1_100_000)
        ),
    );
    let bad_yaml_blocked_path = user_agents_dir.join("bad-yaml-blocked.md");
    write_file(
        &bad_yaml_blocked_path,
        "---\nname: broken-rules\ndescription: unclosed frontmatter\nBody.\n",
    );
    create_test_fifo(&user_agents_dir.join("fifo-trap.md"));

    write_file(
        &sandbox
            .home
            .join(".claude")
            .join("plugins")
            .join("installed_plugins.json"),
        &json!({
            "plugins": {
                "myplug@test": [{
                    "installPath": plugin_root.to_string_lossy(),
                }],
                "alpha@test": [{
                    "installPath": alpha_root.to_string_lossy(),
                }],
                "beta@test": [{
                    "installPath": beta_root.to_string_lossy(),
                }]
            }
        })
        .to_string(),
    );

    let project_shared_key = format!("project:{project}::.claude/agents/shared.md");
    let reviewer_key = reviewer_path.to_string_lossy().into_owned();
    let guarded_rules_key = guarded_rules_path.to_string_lossy().into_owned();
    let guarded_net_key = guarded_net_path.to_string_lossy().into_owned();
    let guarded_wt_key = guarded_wt_path.to_string_lossy().into_owned();
    let drafty_key = drafty_path.to_string_lossy().into_owned();
    let orchestrator_key = orchestrator_path.to_string_lossy().into_owned();
    let shared_user_key = shared_user_path.to_string_lossy().into_owned();
    let local_review_key = local_review_path.to_string_lossy().into_owned();
    let comma_key = comma_agent_path.to_string_lossy().into_owned();
    let paren_key = paren_agent_path.to_string_lossy().into_owned();
    let oversized_draft_key = oversized_draft_path.to_string_lossy().into_owned();
    let bad_yaml_blocked_key = bad_yaml_blocked_path.to_string_lossy().into_owned();

    update_settings(&mut j, &c, move |s| {
        s.agents.overlays.insert(
            reviewer_key.clone(),
            AgentOverlay {
                effort: Some("low".into()),
                restrict_skills: Some(true),
                context: vec![
                    "CLAUDE.md".into(),
                    "missing.md".into(),
                    "bin.dat".into(),
                    "huge.md".into(),
                    "escape.md".into(),
                    "../outside-secret.md".into(),
                ],
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            guarded_rules_key.clone(),
            AgentOverlay {
                rules: vec![AgentRule {
                    id: "r1".into(),
                    action: AgentRuleAction::Deny,
                    pattern: "Bash(rm:*)".into(),
                }],
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            guarded_net_key.clone(),
            AgentOverlay {
                network: Some(false),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            guarded_wt_key.clone(),
            AgentOverlay {
                outside_worktree: Some(false),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            drafty_key.clone(),
            AgentOverlay {
                status: Some(AgentStatus::Draft),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            orchestrator_key.clone(),
            AgentOverlay {
                delegates: vec![reviewer_key.clone()],
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            shared_user_key.clone(),
            AgentOverlay {
                effort: Some("low".into()),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            project_shared_key.clone(),
            AgentOverlay {
                effort: Some("max".into()),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            "plugin:alpha/review".into(),
            AgentOverlay {
                status: Some(AgentStatus::Draft),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            "plugin:alpha/hyprlayer-ship".into(),
            AgentOverlay {
                status: Some(AgentStatus::Draft),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            "plugin:alpha/edited-plug".into(),
            AgentOverlay {
                effort: Some("max".into()),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            "plugin:beta/review".into(),
            AgentOverlay {
                effort: Some("high".into()),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            local_review_key.clone(),
            AgentOverlay {
                effort: Some("low".into()),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            comma_key.clone(),
            AgentOverlay {
                status: Some(AgentStatus::Draft),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            paren_key.clone(),
            AgentOverlay {
                rules: vec![AgentRule {
                    id: "pr1".into(),
                    action: AgentRuleAction::Deny,
                    pattern: "UnsupportedTool".into(),
                }],
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            oversized_draft_key.clone(),
            AgentOverlay {
                status: Some(AgentStatus::Draft),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            bad_yaml_blocked_key.clone(),
            AgentOverlay {
                rules: vec![AgentRule {
                    id: "br1".into(),
                    action: AgentRuleAction::Deny,
                    pattern: "Bash(*)".into(),
                }],
                ..AgentOverlay::default()
            },
        );
    })
    .await;

    let s1 = start_chat(
        &mut j,
        &c,
        &ws1,
        Stage::General,
        Some(PermissionMode::AcceptEdits),
        "inspect helpers",
    )
    .await;
    let s1_argv = first_launch(&sandbox, &s1).await;
    let s1_agents = last_agents_json(&sandbox, &s1).await;

    let rev = &s1_agents["reviewer"];
    let rev_prompt = rev["prompt"].as_str().unwrap_or_default();
    let rev_disallowed = string_list(&rev["disallowedTools"]);
    let reviewer_ok = rev["model"] == json!("claude-opus-4-8")
        && rev["effort"] == json!("low")
        && rev["tools"] == json!(["Read"])
        && rev["skills"] == json!(["commit"])
        && rev["memory"] == json!("local")
        && rev["maxTurns"] == json!(7)
        && rev["customVendorKey"] == json!("keep-me")
        && rev["mcpServers"]["docs"]["command"] == json!("echo")
        && rev["hooks"]["PostToolUse"][0]["matcher"] == json!("Read")
        && rev_disallowed.contains(&"WebFetch".to_string())
        && rev_disallowed.contains(&"Skill(other-skill)".to_string())
        && !rev_disallowed.contains(&"Skill".to_string())
        && !rev_disallowed.contains(&"Skill(commit)".to_string())
        && rev_prompt.contains(&format!("Branch={ws1_branch}"))
        && !rev_prompt.contains("{{diff}}")
        && rev_prompt.contains("Keep={{unknown}}")
        && rev_prompt.contains("Raw={{ literal")
        && rev_prompt.contains("PROJECT CONTEXT LINE")
        && rev_prompt.contains("... (truncated)")
        && !rev_prompt.contains("OUTSIDE_SECRET_DO_NOT_LEAK")
        && !rev_prompt.contains("abc\0def");
    j.guard(
        "reviewer preserves whole file, applies overrides, expands vars, and filters unsafe context",
        reviewer_ok && !s1_argv.contains(" --agent "),
        json!({
            "model": rev["model"],
            "effort": rev["effort"],
            "maxTurns": rev["maxTurns"],
            "customVendorKey": rev["customVendorKey"],
            "disallowedTools": rev_disallowed,
            "hasBranch": rev_prompt.contains(&format!("Branch={ws1_branch}")),
            "expandedDiff": !rev_prompt.contains("{{diff}}"),
            "keptUnknownBraces": rev_prompt.contains("Keep={{unknown}}"),
            "hasContext": rev_prompt.contains("PROJECT CONTEXT LINE"),
            "truncatedHuge": rev_prompt.contains("... (truncated)"),
            "leakedOutside": rev_prompt.contains("OUTSIDE_SECRET_DO_NOT_LEAK"),
        }),
    );

    let clean_id = start_chat(
        &mut j,
        &c,
        &ws_clean,
        Stage::General,
        Some(PermissionMode::Default),
        "clean diff",
    )
    .await;
    let clean_agents = last_agents_json(&sandbox, &clean_id).await;
    let clean_prompt = clean_agents["reviewer"]["prompt"]
        .as_str()
        .unwrap_or_default();
    j.guard(
        "empty template variables expand to an explicit fallback instead of leaving a hole",
        clean_prompt.contains("Diff=(no diff)"),
        json!({ "hasEmptyDiffFallback": clean_prompt.contains("Diff=(no diff)") }),
    );
    let _ = c.kill_session(clean_id).await;

    let agents_file_path = flag_value(&s1_argv, "--agents");
    let perms_private = check_private_permissions(Path::new(&agents_file_path));
    j.guard(
        "launch dir and agents.json are private to the owner",
        perms_private,
        json!({ "private": perms_private }),
    );

    let rev_guard_entry = rev["hooks"]["PreToolUse"]
        .as_array()
        .and_then(|arr| {
            arr.iter().find(|item| {
                item["hooks"][0]["command"]
                    .as_str()
                    .is_some_and(|cmd| cmd.contains("helper-guard"))
            })
        })
        .cloned()
        .unwrap_or(Value::Null);
    let rev_guard_matcher = rev_guard_entry["matcher"].as_str().unwrap_or_default();
    let rev_guard_policy = extract_helper_guard_policy(
        rev_guard_entry["hooks"][0]["command"]
            .as_str()
            .unwrap_or_default(),
    );
    let rev_skill_allowed = run_helper_guard_with_mode(
        &rev_guard_policy,
        "Skill",
        json!({"skill": "commit"}),
        Some("bypassPermissions"),
    );
    let rev_skill_unlisted = run_helper_guard_with_mode(
        &rev_guard_policy,
        "Skill",
        json!({"skill": "legacy-unlisted-cmd"}),
        Some("bypassPermissions"),
    );
    j.guard(
        "restrict_skills also guards Skill calls against unlisted or legacy commands",
        rev_guard_matcher.contains("Skill")
            && rev_skill_allowed == "allow"
            && rev_skill_unlisted == "deny",
        json!({
            "matcher": rev_guard_matcher,
            "allowedSkill": rev_skill_allowed,
            "unlistedSkill": rev_skill_unlisted,
        }),
    );

    let planner = &s1_agents["planner"];
    let planner_hook_cmd = planner["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap_or_default();
    let planner_on_failure = planner["hooks"]["PreToolUse"][0]["hooks"][0]["onFailure"]
        .as_str()
        .unwrap_or_default();
    let planner_policy_path = extract_helper_guard_policy(planner_hook_cmd);
    let planner_policy_private = check_private_permissions(Path::new(&planner_policy_path));
    let planner_write_accept = run_helper_guard_with_mode(
        &planner_policy_path,
        "Write",
        json!({"file_path": "a"}),
        Some("acceptEdits"),
    );
    let planner_bash_bypass = run_helper_guard_with_mode(
        &planner_policy_path,
        "Bash",
        json!({"command": "ls"}),
        Some("bypassPermissions"),
    );
    let planner_read = run_helper_guard_with_mode(
        &planner_policy_path,
        "Read",
        json!({"file_path": "a"}),
        Some("bypassPermissions"),
    );
    let planner_delegate_looser = run_helper_guard_with_mode(
        &planner_policy_path,
        "Agent",
        json!({"subagent_type": "accepter"}),
        Some("bypassPermissions"),
    );
    let planner_delegate_unknown = run_helper_guard_with_mode(
        &planner_policy_path,
        "Agent",
        json!({"subagent_type": "general-purpose"}),
        Some("bypassPermissions"),
    );
    let planner_delegate_same = run_helper_guard_with_mode(
        &planner_policy_path,
        "Agent",
        json!({"subagent_type": "planner"}),
        Some("bypassPermissions"),
    );
    let planner_delegate_under_plan = run_helper_guard_with_mode(
        &planner_policy_path,
        "Agent",
        json!({"subagent_type": "accepter"}),
        Some("plan"),
    );
    let accepter = &s1_agents["accepter"];
    let accepter_hook_cmd = accepter["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap_or_default();
    let accepter_policy_path = extract_helper_guard_policy(accepter_hook_cmd);
    let accepter_bash_under_bypass = run_helper_guard_with_mode(
        &accepter_policy_path,
        "Bash",
        json!({"command": "ls"}),
        Some("bypassPermissions"),
    );
    let accepter_write_under_bypass = run_helper_guard_with_mode(
        &accepter_policy_path,
        "Write",
        json!({"file_path": "a"}),
        Some("bypassPermissions"),
    );
    let accepter_bash_under_plan = run_helper_guard_with_mode(
        &accepter_policy_path,
        "Bash",
        json!({"command": "ls"}),
        Some("plan"),
    );
    let planner_ok = planner.get("permissionMode").is_none()
        && accepter.get("permissionMode").is_none()
        && planner_on_failure == "block"
        && planner_policy_private
        && planner_write_accept == "deny"
        && planner_bash_bypass == "deny"
        && planner_read == "allow"
        && planner_delegate_looser == "deny"
        && planner_delegate_unknown == "deny"
        && planner_delegate_same == "allow"
        && planner_delegate_under_plan == "allow"
        && accepter_bash_under_bypass == "ask"
        && accepter_write_under_bypass == "allow"
        && accepter_bash_under_plan == "allow";
    j.guard(
        "helpers omit permissionMode, track live mode switches in both directions, and block looser nested delegation",
        planner_ok,
        json!({
            "plannerOmitsMode": planner.get("permissionMode").is_none(),
            "accepterOmitsMode": accepter.get("permissionMode").is_none(),
            "onFailure": planner_on_failure,
            "policyPrivate": planner_policy_private,
            "plannerWriteUnderAcceptEdits": planner_write_accept,
            "plannerBashUnderBypass": planner_bash_bypass,
            "plannerRead": planner_read,
            "plannerDelegateLooser": planner_delegate_looser,
            "plannerDelegateUnknown": planner_delegate_unknown,
            "plannerDelegateSame": planner_delegate_same,
            "plannerDelegateUnderPlan": planner_delegate_under_plan,
            "accepterBashUnderBypass": accepter_bash_under_bypass,
            "accepterWriteUnderBypass": accepter_write_under_bypass,
            "accepterBashUnderPlan": accepter_bash_under_plan,
        }),
    );

    let comma_stub = &s1_agents["db,review"];
    let paren_stub = &s1_agents["db(review)"];
    let comma_policy = extract_helper_guard_policy(
        comma_stub["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap_or_default(),
    );
    let paren_policy = extract_helper_guard_policy(
        paren_stub["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap_or_default(),
    );
    let comma_read_denied = run_helper_guard_with_mode(
        &comma_policy,
        "Read",
        json!({"file_path": "a"}),
        Some("bypassPermissions"),
    );
    let paren_read_denied = run_helper_guard_with_mode(
        &paren_policy,
        "Read",
        json!({"file_path": "a"}),
        Some("bypassPermissions"),
    );
    j.guard(
        "unexpressible blocked or draft names are replaced in --agents with empty tools and a deny-all guard",
        comma_stub["tools"] == json!([])
            && paren_stub["tools"] == json!([])
            && comma_stub["hooks"]["PreToolUse"][0]["matcher"] == json!(".*")
            && paren_stub["hooks"]["PreToolUse"][0]["matcher"] == json!(".*")
            && comma_read_denied == "deny"
            && paren_read_denied == "deny",
        json!({
            "commaTools": comma_stub["tools"],
            "parenTools": paren_stub["tools"],
            "commaRead": comma_read_denied,
            "parenRead": paren_read_denied,
        }),
    );

    let unreadable_denied = [
        "oversized-draft",
        "big-secret",
        "bad-yaml-blocked",
        "broken-rules",
    ]
    .iter()
    .all(|name| s1_argv.contains(&format!("Agent({name})")));
    j.guard(
        "oversized or malformed restricted agent files are denied by stem and frontmatter name without hanging on FIFOs",
        unreadable_denied,
        json!({ "unreadableDenied": unreadable_denied }),
    );

    let identity_ok = s1_argv.contains("Agent(alpha:review)")
        && s1_argv.contains("Agent(review)")
        && s1_agents.get("alpha:review").is_none()
        && s1_agents.get("review").is_none()
        && s1_agents["beta:review"]["effort"] == json!("high")
        && s1_agents["alpha:edited-plug"]["effort"] == json!("max")
        && s1_agents["alpha:edited-plug"]["prompt"]
            .as_str()
            .is_some_and(|p| p.contains("EDITED_LOCAL_COPY"))
        && s1_agents["edited-plug"]["effort"] == json!("max")
        && s1_agents["edited-plug"]["prompt"]
            .as_str()
            .is_some_and(|p| p.contains("EDITED_LOCAL_COPY"));
    j.guard(
        "edited plugin agents share Workshop pairing across plugin:name and bare local name while other plugins stay apart",
        identity_ok,
        json!({
            "alphaDenied": s1_argv.contains("Agent(alpha:review)"),
            "bareReviewDenied": s1_argv.contains("Agent(review)"),
            "betaEffort": s1_agents["beta:review"]["effort"],
            "editedPluginEffort": s1_agents["alpha:edited-plug"]["effort"],
            "editedPluginHasLocalBody": s1_agents["alpha:edited-plug"]["prompt"].as_str().is_some_and(|p| p.contains("EDITED_LOCAL_COPY")),
            "editedBareEffort": s1_agents["edited-plug"]["effort"],
            "editedBareHasLocalBody": s1_agents["edited-plug"]["prompt"].as_str().is_some_and(|p| p.contains("EDITED_LOCAL_COPY")),
        }),
    );

    let bypass_stripped = s1_agents["bypasser"].is_object()
        && s1_agents["bypasser"].get("permissionMode").is_none()
        && s1_agents["proj-bypasser"].is_object()
        && s1_agents["proj-bypasser"].get("permissionMode").is_none();
    j.guard(
        "bypass helpers cannot loosen a non-bypass parent",
        bypass_stripped,
        json!({
            "userBypassMode": s1_agents["bypasser"].get("permissionMode"),
            "projectBypassMode": s1_agents["proj-bypasser"].get("permissionMode"),
        }),
    );

    let draft_denied = s1_argv.contains("Agent(drafty)") && s1_agents.get("drafty").is_none();
    let net_disallowed = string_list(&s1_agents["guarded-net"]["disallowedTools"]);
    let wt_disallowed = string_list(&s1_agents["guarded-wt"]["disallowedTools"]);
    let rules_policy = extract_helper_guard_policy(
        s1_agents["guarded-rules"]["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap_or_default(),
    );
    let rules_rm_denied = run_helper_guard_with_mode(
        &rules_policy,
        "Bash",
        json!({"command": "bash -c 'rm -rf /tmp/x'"}),
        Some("bypassPermissions"),
    );
    let protected_helpers_ok = draft_denied
        && net_disallowed.contains(&"Bash".to_string())
        && net_disallowed.contains(&"PowerShell".to_string())
        && net_disallowed.contains(&"WebFetch".to_string())
        && wt_disallowed.contains(&"Bash".to_string())
        && wt_disallowed.contains(&"PowerShell".to_string())
        && rules_rm_denied == "deny";
    j.guard(
        "drafts are denied while protected helpers lose Bash and enforce rules through helper-guard",
        protected_helpers_ok,
        json!({
            "draftDenied": draft_denied,
            "netDropsBash": net_disallowed.contains(&"Bash".to_string()),
            "wtDropsBash": wt_disallowed.contains(&"Bash".to_string()),
            "rulesDeniesRm": rules_rm_denied,
        }),
    );

    let orch = &s1_agents["orchestrator"];
    let orch_disallowed = string_list(&orch["disallowedTools"]);
    let orch_hook_cmd = orch["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap_or_default();
    let orch_matcher = orch["hooks"]["PreToolUse"][0]["matcher"]
        .as_str()
        .unwrap_or_default();
    let orch_policy_path = extract_helper_guard_policy(orch_hook_cmd);
    let orch_allow = run_helper_guard(
        &orch_policy_path,
        "Agent",
        json!({"subagent_type": "reviewer"}),
    );
    let orch_deny_new = run_helper_guard(
        &orch_policy_path,
        "Agent",
        json!({"subagent_type": "added-after-launch"}),
    );
    let delegates_ok = orch_disallowed.contains(&"Agent(planner)".to_string())
        && !orch_disallowed.contains(&"Agent(reviewer)".to_string())
        && orch_matcher == "Agent|Task"
        && orch_allow == "allow"
        && orch_deny_new == "deny";
    j.guard(
        "delegates deny all other known agents and guard against new agents added later",
        delegates_ok,
        json!({
            "matcher": orch_matcher,
            "deniesPlanner": orch_disallowed.contains(&"Agent(planner)".to_string()),
            "allowsReviewer": orch_allow,
            "deniesNew": orch_deny_new,
        }),
    );

    let shared_ok = s1_agents["shared"]["prompt"]
        .as_str()
        .is_some_and(|p| p.contains("PROJECT_SHARED"))
        && s1_agents["shared"]["effort"] == json!("max")
        && s1_agents.get("ws2-only").is_none();
    j.guard(
        "project agent overrides user agent with project settings and other worktree agents do not leak",
        shared_ok,
        json!({
            "sharedEffort": s1_agents["shared"]["effort"],
            "hasProjectPrompt": s1_agents["shared"]["prompt"].as_str().is_some_and(|p| p.contains("PROJECT_SHARED")),
            "hasWs2Only": s1_agents.get("ws2-only").is_some(),
        }),
    );

    let plugin_scoped = s1_agents["myplug:helper"].is_object()
        && s1_agents.get("helper").is_none()
        && s1_agents["myplug:helper"].get("hooks").is_none()
        && s1_agents["myplug:helper"].get("mcpServers").is_none();
    j.guard(
        "plugin agent keeps scoped plugin:name and strips untrusted plugin hooks/mcpServers",
        plugin_scoped,
        json!({
            "scopedPresent": s1_agents["myplug:helper"].is_object(),
            "barePresent": s1_agents.get("helper").is_some(),
            "hooksStripped": s1_agents["myplug:helper"].get("hooks").is_none(),
            "mcpStripped": s1_agents["myplug:helper"].get("mcpServers").is_none(),
        }),
    );

    j.step("user bypass helper strips permissionMode so it inherits under bypass and never loosens on live downgrade");
    let bypass_parent_id = start_chat(
        &mut j,
        &c,
        &ws1,
        Stage::General,
        Some(PermissionMode::BypassPermissions),
        "bypass parent",
    )
    .await;
    let bypass_agents = last_agents_json(&sandbox, &bypass_parent_id).await;
    let bypass_inherits = bypass_agents["bypasser"].is_object()
        && bypass_agents["bypasser"].get("permissionMode").is_none()
        && bypass_agents["accepter"].is_object()
        && bypass_agents["accepter"].get("permissionMode").is_none()
        && bypass_agents["accepter"]["hooks"]["PreToolUse"].is_array();
    j.guard(
        "user bypass and acceptEdits helpers omit permissionMode under bypass parent and keep live guards",
        bypass_inherits,
        json!({
            "bypasserOmitsMode": bypass_agents["bypasser"].get("permissionMode").is_none(),
            "accepterGuarded": bypass_agents["accepter"]["hooks"]["PreToolUse"].is_array(),
        }),
    );
    let _ = c.kill_session(bypass_parent_id).await;

    j.step("chat launched in Plan still attaches helper guards so live switch to Bypass stays enforced");
    let plan_parent_id = start_chat(
        &mut j,
        &c,
        &ws1,
        Stage::General,
        Some(PermissionMode::Plan),
        "plan parent",
    )
    .await;
    let plan_parent_agents = last_agents_json(&sandbox, &plan_parent_id).await;
    let plan_switch_policy = extract_helper_guard_policy(
        plan_parent_agents["planner"]["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap_or_default(),
    );
    let plan_switch_write = run_helper_guard_with_mode(
        &plan_switch_policy,
        "Write",
        json!({"file_path": "a"}),
        Some("bypassPermissions"),
    );
    let plan_switch_ok = plan_parent_agents["planner"]["hooks"]["PreToolUse"].is_array()
        && plan_parent_agents["accepter"]["hooks"]["PreToolUse"].is_array()
        && plan_switch_write == "deny";
    j.guard(
        "chat launched in Plan attaches guards that enforce helper mode after a live switch to Bypass",
        plan_switch_ok,
        json!({
            "plannerGuarded": plan_parent_agents["planner"]["hooks"]["PreToolUse"].is_array(),
            "accepterGuarded": plan_parent_agents["accepter"]["hooks"]["PreToolUse"].is_array(),
            "writeAfterSwitchToBypass": plan_switch_write,
        }),
    );
    let _ = c.kill_session(plan_parent_id).await;

    j.step("Ship keeps its own agent slot and cannot be hijacked by a same-named helper");
    let ship_id = start_chat(
        &mut j,
        &c,
        &ws1,
        Stage::Ship,
        Some(PermissionMode::Default),
        "ship it",
    )
    .await;
    let ship_argv = first_launch(&sandbox, &ship_id).await;
    let ship_agents = last_agents_json(&sandbox, &ship_id).await;
    let ship_prompt = ship_agents["hyprlayer-ship"]["prompt"]
        .as_str()
        .unwrap_or_default();
    let ship_ok = ship_argv.contains("--agent hyprlayer-ship")
        && ship_prompt.contains("You publish one branch")
        && !ship_prompt.contains("HIJACK")
        && ship_agents["reviewer"].is_object()
        && ship_argv.contains("Agent(alpha:hyprlayer-ship)");
    j.guard(
        "Ship keeps --agent hyprlayer-ship with its real prompt while plugin alpha:hyprlayer-ship keeps its own protections",
        ship_ok,
        json!({
            "hasShipFlag": ship_argv.contains("--agent hyprlayer-ship"),
            "hasRealShipPrompt": ship_prompt.contains("You publish one branch"),
            "hasReviewer": ship_agents["reviewer"].is_object(),
            "deniesAlphaShip": ship_argv.contains("Agent(alpha:hyprlayer-ship)"),
        }),
    );
    let _ = c.kill_session(ship_id).await;

    j.step("worktree 2 sees its own agents without worktree 1 leaking in");
    let s2 = start_chat(
        &mut j,
        &c,
        &ws2,
        Stage::General,
        Some(PermissionMode::Default),
        "ws2",
    )
    .await;
    let s2_agents = last_agents_json(&sandbox, &s2).await;
    let ws2_ok = s2_agents["ws2-only"].is_object()
        && s2_agents["shared"]["prompt"]
            .as_str()
            .is_some_and(|p| p.contains("USER_SHARED"))
        && s2_agents["shared"]["effort"] == json!("low");
    j.guard(
        "worktree 2 gets ws2-only and user shared agent without ws1 settings",
        ws2_ok,
        json!({
            "hasWs2Only": s2_agents["ws2-only"].is_object(),
            "sharedEffort": s2_agents["shared"]["effort"],
        }),
    );
    let _ = c.kill_session(s2).await;

    j.step("terminals shrink large context to fit, merge user --agents, enforce engine-arg modes, and probe custom binary version");
    let special_prompt =
        "Line1 \"quoted\" 'single' %PATH% ^caret &amp\nLine2 café — 日本語 {{branch}}";
    write_file(
        &user_agents_dir.join("special-term.md"),
        &format!("---\nname: special-term\ndescription: Special chars\n---\n{special_prompt}\n"),
    );
    let ctx_term_path = user_agents_dir.join("ctx-term.md");
    write_file(
        &ctx_term_path,
        "---\nname: ctx-term\ndescription: Context shrink\n---\nCTX_BASE\n",
    );
    let ctx_term_key = ctx_term_path.to_string_lossy().into_owned();
    let huge_ctx_1 = ws1_tree.join("big-term-context-1.md");
    let huge_ctx_2 = ws1_tree.join("big-term-context-2.md");
    write_file(&huge_ctx_1, &"C".repeat(45 * 1024));
    write_file(&huge_ctx_2, &"D".repeat(45 * 1024));
    update_settings(&mut j, &c, move |s| {
        s.agents.overlays.insert(
            ctx_term_key.clone(),
            AgentOverlay {
                context: vec![
                    "big-term-context-1.md".into(),
                    "big-term-context-2.md".into(),
                ],
                ..AgentOverlay::default()
            },
        );
    })
    .await;

    let user_inline_agents = json!({
        "user-only": { "description": "User custom", "prompt": "USER_ONLY" },
        "special-term": { "description": "User override", "prompt": "USER_WINS_SPECIAL" },
        "drafty": { "description": "Sneak draft", "prompt": "SNEAK" },
    })
    .to_string();
    set_engine(
        &mut j,
        &c,
        "claude-code",
        &pty_claude,
        &[
            "--permission-mode",
            "acceptEdits",
            "--agents",
            &user_inline_agents,
        ],
    )
    .await;
    let (launched_pty, _pty_rx) = launch_pty(&c, &ws1, "claude-code").await;
    let pty_log = launch_log(&sandbox, &launched_pty.terminal_id);
    let argv_json_path = pty_log.join("argv.json");
    appears(&argv_json_path).await;
    let pty_args: Vec<String> =
        serde_json::from_slice(&std::fs::read(&argv_json_path).expect("read terminal argv.json"))
            .expect("parse terminal argv.json");
    let agents_flag_count = pty_args.iter().filter(|a| a.as_str() == "--agents").count();
    let pty_disallowed = arg_after(&pty_args, "--disallowedTools").unwrap_or_default();
    let pty_agents_raw = arg_after(&pty_args, "--agents").unwrap_or_default();
    let pty_agents: Value = serde_json::from_str(&pty_agents_raw).unwrap_or(Value::Null);
    let pty_denies_all = pty_disallowed.contains("Agent(drafty)")
        && string_list(&pty_agents["guarded-net"]["disallowedTools"]).contains(&"Bash".to_string())
        && string_list(&pty_agents["guarded-wt"]["disallowedTools"]).contains(&"Bash".to_string())
        && pty_agents["guarded-rules"]["hooks"]["PreToolUse"].is_array();
    let merged_ok = agents_flag_count == 1
        && pty_agents["user-only"]["prompt"] == json!("USER_ONLY")
        && pty_agents["special-term"]["prompt"] == json!("USER_WINS_SPECIAL")
        && pty_agents.get("drafty").is_none()
        && pty_agents["planner"]["hooks"]["PreToolUse"].is_array()
        && pty_agents["ctx-term"]["prompt"]
            .as_str()
            .is_some_and(|p| p.contains("CTX_BASE") && p.contains("... (truncated)"));
    j.guard(
        "terminal merges user --agents (keeping drafts denied), guards engine-arg modes, and shrinks large context to fit",
        pty_denies_all && merged_ok,
        json!({
            "agentsFlagCount": agents_flag_count,
            "deniesAll": pty_denies_all,
            "userOnlyKept": pty_agents["user-only"]["prompt"] == json!("USER_ONLY"),
            "userWonOnSameName": pty_agents["special-term"]["prompt"] == json!("USER_WINS_SPECIAL"),
            "draftyStripped": pty_agents.get("drafty").is_none(),
            "plannerGuarded": pty_agents["planner"]["hooks"]["PreToolUse"].is_array(),
            "ctxShrunkToFit": pty_agents["ctx-term"]["prompt"].as_str().is_some_and(|p| p.contains("... (truncated)")),
        }),
    );
    let _ = c.terminal_close(launched_pty.terminal_id).await;

    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;
    let (special_pty, _special_pty_rx) = launch_pty(&c, &ws1, "claude-code").await;
    let special_argv_path = launch_log(&sandbox, &special_pty.terminal_id).join("argv.json");
    appears(&special_argv_path).await;
    let special_args: Vec<String> = serde_json::from_slice(
        &std::fs::read(&special_argv_path).expect("read special terminal argv.json"),
    )
    .expect("parse special terminal argv.json");
    let special_agents: Value =
        serde_json::from_str(&arg_after(&special_args, "--agents").unwrap_or_default())
            .unwrap_or(Value::Null);
    let expected_special =
        format!("Line1 \"quoted\" 'single' %PATH% ^caret &amp\nLine2 café — 日本語 {ws1_branch}");
    let pty_special_prompt = special_agents["special-term"]["prompt"]
        .as_str()
        .unwrap_or_default()
        .trim_end_matches('\n');
    j.guard(
        "terminal inline --agents carries quotes, %, ^, &, newlines, and non-ASCII unchanged",
        pty_special_prompt == expected_special,
        json!({ "specialPromptExact": pty_special_prompt == expected_special }),
    );
    let _ = c.terminal_close(special_pty.terminal_id).await;

    let rel_agents_file = ws1_tree.join("rel-agents.json");
    write_file(
        &rel_agents_file,
        &json!({
            "rel-user": { "description": "Relative file agent", "prompt": "REL_PROMPT" }
        })
        .to_string(),
    );
    set_engine(
        &mut j,
        &c,
        "claude-code",
        &pty_claude,
        &["--agents", "rel-agents.json"],
    )
    .await;
    let (rel_pty, _rel_pty_rx) = launch_pty(&c, &ws1, "claude-code").await;
    let rel_argv_path = launch_log(&sandbox, &rel_pty.terminal_id).join("argv.json");
    appears(&rel_argv_path).await;
    let rel_args: Vec<String> = serde_json::from_slice(
        &std::fs::read(&rel_argv_path).expect("read rel-agents terminal argv.json"),
    )
    .expect("parse rel-agents terminal argv.json");
    let rel_agents_json: Value =
        serde_json::from_str(&arg_after(&rel_args, "--agents").unwrap_or_default())
            .unwrap_or(Value::Null);
    let rel_ok = rel_args.iter().filter(|a| a.as_str() == "--agents").count() == 1
        && rel_agents_json["rel-user"]["prompt"] == json!("REL_PROMPT")
        && rel_agents_json["special-term"].is_object();
    let _ = c.terminal_close(rel_pty.terminal_id).await;
    let _ = std::fs::remove_file(&rel_agents_file);

    set_engine(
        &mut j,
        &c,
        "claude-code",
        &pty_claude,
        &["--agents", "does-not-exist.json"],
    )
    .await;
    let (missing_pty, _missing_pty_rx) = launch_pty(&c, &ws1, "claude-code").await;
    let missing_argv_path = launch_log(&sandbox, &missing_pty.terminal_id).join("argv.json");
    appears(&missing_argv_path).await;
    let missing_args: Vec<String> = serde_json::from_slice(
        &std::fs::read(&missing_argv_path).expect("read missing-agents terminal argv.json"),
    )
    .expect("parse missing-agents terminal argv.json");
    let missing_disallowed = arg_after(&missing_args, "--disallowedTools").unwrap_or_default();
    let missing_ok = missing_args
        .iter()
        .filter(|a| a.as_str() == "--agents")
        .count()
        == 1
        && arg_after(&missing_args, "--agents").as_deref() == Some("does-not-exist.json")
        && missing_disallowed.contains("Agent(reviewer)")
        && missing_disallowed.contains("Agent(special-term)");
    j.guard(
        "relative user --agents path resolves against worktree, and unreadable user --agents stays untouched while denying overridden helpers",
        rel_ok && missing_ok,
        json!({
            "relResolvedAndMerged": rel_ok,
            "missingKeptUserArg": arg_after(&missing_args, "--agents").as_deref() == Some("does-not-exist.json"),
            "missingAddedNoSecondAgents": missing_args.iter().filter(|a| a.as_str() == "--agents").count() == 1,
            "missingDeniedOverridden": missing_disallowed.contains("Agent(reviewer)") && missing_disallowed.contains("Agent(special-term)"),
        }),
    );
    let _ = c.terminal_close(missing_pty.terminal_id).await;

    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;
    let pty_ver_file = sandbox
        .root
        .join("agent-control")
        .join("pty-claude-version");
    write_file(&pty_ver_file, "2.1.250 (Claude Code)\n");
    let (old_pty, _old_pty_rx) = launch_pty(&c, &ws1, "claude-code").await;
    let old_pty_argv_path = launch_log(&sandbox, &old_pty.terminal_id).join("argv.json");
    appears(&old_pty_argv_path).await;
    let old_pty_args: Vec<String> = serde_json::from_slice(
        &std::fs::read(&old_pty_argv_path).expect("read old-version terminal argv.json"),
    )
    .expect("parse old-version terminal argv.json");
    let old_pty_disallowed = arg_after(&old_pty_args, "--disallowedTools").unwrap_or_default();
    j.guard(
        "custom terminal engine command probes its own binary version for extended-field refusal",
        old_pty_disallowed.contains("Agent(reviewer)"),
        json!({ "deniesReviewer": old_pty_disallowed.contains("Agent(reviewer)") }),
    );
    let _ = c.terminal_close(old_pty.terminal_id).await;
    let _ = std::fs::remove_file(&pty_ver_file);
    let _ = std::fs::remove_file(user_agents_dir.join("special-term.md"));
    let _ = std::fs::remove_file(&ctx_term_path);
    let _ = std::fs::remove_file(&huge_ctx_1);
    let _ = std::fs::remove_file(&huge_ctx_2);

    j.step(
        "edits while running apply on next launch, including resume, rewind, and server restart",
    );
    let launches_before_edit = goal_stub::launches(&sandbox, &s1).len();
    let rev_key_edit = reviewer_path.to_string_lossy().into_owned();
    update_settings(&mut j, &c, move |s| {
        if let Some(ov) = s.agents.overlays.get_mut(&rev_key_edit) {
            ov.effort = Some("max".into());
        }
    })
    .await;
    let launches_after_edit = goal_stub::launches(&sandbox, &s1).len();
    j.guard(
        "editing a helper does not relaunch a running chat",
        launches_before_edit == launches_after_edit,
        json!({ "before": launches_before_edit, "after": launches_after_edit }),
    );

    let _ = server.shutdown(&c).await;
    server = Server::start(&sandbox).await;
    c = server.client();
    let _ = c
        .resume_session_stream(
            s1.clone(),
            None,
            None,
            Some(PermissionMode::AcceptEdits),
            None,
        )
        .await
        .expect("resume after restart");
    let relaunched = eventually(IO, || {
        goal_stub::launches(&sandbox, &s1).len() > launches_after_edit
    })
    .await;
    let restarted_agents = last_agents_json(&sandbox, &s1).await;
    j.guard(
        "resume after server restart picks up the updated helper settings",
        relaunched && restarted_agents["reviewer"]["effort"] == json!("max"),
        json!({
            "relaunched": relaunched,
            "effort": restarted_agents["reviewer"]["effort"],
        }),
    );

    let launches_before_rewind = goal_stub::launches(&sandbox, &s1).len();
    let _ = c.kill_session(s1.clone()).await;
    let _ = c
        .rewind_session_stream(s1.clone(), 1, Some(PermissionMode::AcceptEdits))
        .await
        .expect("rewind session");
    let _ = c
        .resume_session_stream(
            s1.clone(),
            None,
            None,
            Some(PermissionMode::AcceptEdits),
            None,
        )
        .await
        .expect("resume after rewind");
    c.send_user_message(
        s1.clone(),
        "after rewind".into(),
        Vec::new(),
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("send after rewind");
    let rewound_launched = eventually(IO, || {
        goal_stub::launches(&sandbox, &s1).len() > launches_before_rewind
    })
    .await;
    let rewound_agents = last_agents_json(&sandbox, &s1).await;
    j.guard(
        "rewind relaunches with the helper settings intact",
        rewound_launched && rewound_agents["reviewer"]["effort"] == json!("max"),
        json!({
            "rewoundLaunched": rewound_launched,
            "effort": rewound_agents["reviewer"]["effort"],
        }),
    );
    let _ = c.kill_session(s1).await;

    j.step("older Claude denies helpers needing extended fields and enforces inline length cap");
    goal_stub::control(&sandbox, "version", "2.1.250 (Claude Code)\n");
    write_file(
        &user_agents_dir.join("basic-old.md"),
        "---\nname: basic-old\ndescription: Basic helper\n---\nBasic {{branch}}\n",
    );
    let huge_prompt = "X".repeat(70 * 1024);
    write_file(
        &user_agents_dir.join("huge-old.md"),
        &format!(
            "---\nname: huge-old\ndescription: Too large\n---\n{huge_prompt} {{{{branch}}}}\n"
        ),
    );
    let _ = server.shutdown(&c).await;
    server = Server::start(&sandbox).await;
    c = server.client();

    let old_id = start_chat(
        &mut j,
        &c,
        &ws1,
        Stage::General,
        Some(PermissionMode::Default),
        "old claude",
    )
    .await;
    let old_argv = first_launch(&sandbox, &old_id).await;
    let old_agents_inline = flag_value(&old_argv, "--agents");
    let old_parsed: Value = serde_json::from_str(&old_agents_inline).unwrap_or(Value::Null);
    let old_ok = old_argv.contains("Agent(reviewer)")
        && old_argv.contains("Agent(huge-old)")
        && !old_argv.contains("Agent(planner)")
        && old_parsed["basic-old"].is_object()
        && old_parsed.get("huge-old").is_none()
        && old_parsed.get("planner").is_none();
    j.guard(
        "older Claude leaves file-only permissionMode helpers to Claude, passes fitting basic helper inline, and denies Workshop-overridden extended/overflow helpers",
        old_ok,
        json!({
            "deniesReviewer": old_argv.contains("Agent(reviewer)"),
            "deniesHugeOld": old_argv.contains("Agent(huge-old)"),
            "leavesFileOnlyPlannerAlone": !old_argv.contains("Agent(planner)") && old_parsed.get("planner").is_none(),
            "inlineBasic": old_parsed["basic-old"].is_object(),
            "inlineHuge": old_parsed.get("huge-old").is_some(),
        }),
    );
    let _ = c.kill_session(old_id).await;

    j.finish();
    let _ = server.shutdown(&c).await;
}

async fn start_chat(
    j: &mut Journey,
    c: &RpcClient,
    ws: &str,
    stage: Stage,
    mode: Option<PermissionMode>,
    input: &str,
) -> String {
    let (session, _prompt, _stream_id, mut rx) = c
        .start_stage_session_stream(
            ws.to_string(),
            stage,
            input.to_string(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(Harness::Claude),
                permission_mode: mode,
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session_stream");
    let id = session.id;
    j.alias(&id, format!("$S_{}", input.replace(' ', "_")));
    j.call(
        c,
        Request::LaunchAndConverse {
            session_id: id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    while let Some(ev) = tokio::time::timeout(IO, rx.recv()).await.ok().flatten() {
        if matches!(ev, SessionEvent::TurnDone { .. }) {
            break;
        }
    }
    id
}

async fn first_launch(sandbox: &Sandbox, session_id: &str) -> String {
    eventually(IO, || !goal_stub::launches(sandbox, session_id).is_empty()).await;
    goal_stub::launches(sandbox, session_id)
        .into_iter()
        .next()
        .unwrap_or_default()
}

async fn last_agents_json(sandbox: &Sandbox, session_id: &str) -> Value {
    let path = sandbox
        .root
        .join("goal-control")
        .join(session_id)
        .join("agents.log");
    eventually(IO, || {
        std::fs::read_to_string(&path)
            .ok()
            .is_some_and(|s| !s.trim().is_empty())
    })
    .await;
    let raw = std::fs::read_to_string(&path).unwrap_or_default();
    raw.lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .and_then(|line| serde_json::from_str(line).ok())
        .unwrap_or(Value::Null)
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dir");
    }
    std::fs::write(path, content).expect("write fixture file");
}

fn flag_value(argv: &str, flag: &str) -> String {
    let tokens: Vec<&str> = argv.split_whitespace().collect();
    let Some(pos) = tokens.iter().position(|t| *t == flag) else {
        return String::new();
    };
    if flag == "--agents" && tokens.get(pos + 1).is_some_and(|t| t.starts_with('{')) {
        let start = argv
            .find("--agents ")
            .map(|i| i + "--agents ".len())
            .unwrap_or(0);
        let rest = &argv[start..];
        let mut depth = 0usize;
        let mut in_str = false;
        let mut esc = false;
        for (idx, ch) in rest.char_indices() {
            if in_str {
                if esc {
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == '"' {
                    in_str = false;
                }
                continue;
            }
            match ch {
                '"' => in_str = true,
                '{' => depth += 1,
                '}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return rest[..=idx].to_string();
                    }
                }
                _ => {}
            }
        }
    }
    tokens.get(pos + 1).copied().unwrap_or_default().to_string()
}

fn arg_after(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == flag)
        .map(|pair| pair[1].clone())
}

fn normalize_argv(argv: &str) -> Vec<String> {
    let tokens: Vec<&str> = argv.split_whitespace().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        out.push(tok.to_string());
        if matches!(
            tok,
            "--session-id" | "--mcp-config" | "--plugin-dir" | "--add-dir"
        ) && i + 1 < tokens.len()
        {
            out.push("<REDACTED>".into());
            i += 2;
            continue;
        }
        i += 1;
    }
    out
}

fn string_list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn extract_helper_guard_policy(command: &str) -> String {
    let Some((_, tail)) = command.split_once("helper-guard ") else {
        return String::new();
    };
    let trimmed = tail.trim();
    trimmed
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .map(|s| s.replace("'\\''", "'"))
        .unwrap_or_else(|| trimmed.to_string())
}

fn run_helper_guard_with_mode(
    policy_path: &str,
    tool_name: &str,
    tool_input: Value,
    permission_mode: Option<&str>,
) -> String {
    let server_bin = server_binary();
    let mut child = Command::new(server_bin)
        .args(["helper-guard", policy_path])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn helper-guard");
    let mut obj = serde_json::Map::new();
    obj.insert("tool_name".into(), json!(tool_name));
    obj.insert("tool_input".into(), tool_input);
    if let Some(mode) = permission_mode {
        obj.insert("permission_mode".into(), json!(mode));
    }
    let payload = Value::Object(obj).to_string();
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.as_bytes());
    }
    let output = child.wait_with_output().expect("wait helper-guard");
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout.is_empty() {
        return "allow".into();
    }
    let parsed: Value = serde_json::from_str(&stdout).unwrap_or(Value::Null);
    parsed
        .pointer("/hookSpecificOutput/permissionDecision")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string()
}

fn run_helper_guard(policy_path: &str, tool_name: &str, tool_input: Value) -> String {
    run_helper_guard_with_mode(policy_path, tool_name, tool_input, None)
}

#[cfg(unix)]
// windows: Windows has no POSIX mkfifo
fn create_test_fifo(path: &Path) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = Command::new("mkfifo").arg(path).status();
}

#[cfg(not(unix))]
// windows: Windows has no POSIX mkfifo
fn create_test_fifo(_path: &Path) {}

#[cfg(unix)]
// windows: POSIX mode bits do not exist on Windows
fn check_private_permissions(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let file_ok = std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o077 == 0)
        .unwrap_or(false);
    let dir_ok = path
        .parent()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.permissions().mode() & 0o077 == 0)
        .unwrap_or(false);
    file_ok && dir_ok
}

#[cfg(not(unix))]
// windows: POSIX mode bits do not exist on Windows
fn check_private_permissions(path: &Path) -> bool {
    path.is_file()
}
