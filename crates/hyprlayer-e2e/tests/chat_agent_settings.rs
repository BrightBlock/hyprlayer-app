use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use hyprlayer_core::agents::{AgentOverlay, AgentRule, AgentRuleAction, AgentStatus};
use hyprlayer_core::models::{AgentControlLevel, PermissionMode, PermissionModeOrigin};
use hyprlayer_core::{Harness, Session, SessionEvent, Stage, WorktreeMode};
use hyprlayer_e2e::agent_stub::{set_level, update_settings};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{
    Journey, Request, Sandbox, Server, Value, agy_stub, codex_lead_stub, eventually, goal_stub,
    json, text,
};
use hyprlayer_proto::ControlFrame;
use hyprlayer_server::client::{EventStream, RpcClient};
use hyprlayer_server::streams::StreamStartOpts;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const IO: Duration = Duration::from_secs(30);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_agent_settings() {
    let mut sandbox = Sandbox::new();
    sandbox.set_env("USERPROFILE", sandbox.home.clone());
    sandbox.set_env("XDG_CONFIG_HOME", sandbox.home.join(".config"));
    sandbox.set_env("GIT_CONFIG_GLOBAL", sandbox.home.join(".gitconfig"));
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    goal_stub::control(&sandbox, "idle-turn", "");
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    sandbox.stage_binary("opencode", Path::new(env!("CARGO_BIN_EXE_opencode_stub")));
    let staged_agy_bin = agy_stub::stage(&sandbox, env!("CARGO_BIN_EXE_agy_stub"));

    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("chat_agent_settings", &sandbox);
    let mut server = Server::start(&sandbox).await;
    let mut c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;

    let wt_view = create_workstream(&mut j, &c, &project, "Agent Worktree").await;
    let wt_ws = text(&wt_view, "/item/id");
    let wt_branch = text(&wt_view, "/item/branch");
    let wt_tree = PathBuf::from(text(&wt_view, "/item/worktreePath"));

    let main_view = j
        .call(
            &c,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "Main Checkout".into(),
                base: None,
                mode: WorktreeMode::Inplace,
                branch: Some("main".into()),
                branch_prefix: None,
            },
        )
        .await
        .expect("create inplace workstream");
    let main_ws = text(&main_view, "/item/id");

    let plain_dir = sandbox.root.join("plain-folder");
    std::fs::create_dir_all(&plain_dir).expect("create plain folder");
    let plain_proj = j
        .call(
            &c,
            Request::ImportLocalFolder {
                path: plain_dir.to_string_lossy().into_owned(),
                directory_name: Some("plain-folder".into()),
            },
        )
        .await
        .expect("import local folder");
    let plain_proj_path = text(&plain_proj, "/path");
    let plain_ws_view = j
        .call(
            &c,
            Request::CreateWorkstream {
                project_path: plain_proj_path,
                title: "Plain".into(),
                base: None,
                mode: WorktreeMode::Folder,
                branch: None,
                branch_prefix: None,
            },
        )
        .await
        .expect("create plain folder workstream");
    let plain_ws = text(&plain_ws_view, "/item/id");

    let sub_origin = sandbox.fixture_repo("submod", &[("sub.txt", "sub\n")]);
    let sub_status = Command::new("git")
        .args([
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            &sub_origin.to_string_lossy(),
            "sub",
        ])
        .current_dir(&repo)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("add submodule");
    assert!(sub_status.success(), "git submodule add succeeded");
    let sub_dir = repo.join("sub");
    let sub_proj = j
        .call(
            &c,
            Request::ImportProject {
                path: sub_dir.to_string_lossy().into_owned(),
                branch: None,
                directory_name: None,
                thoughts_dir: None,
                profile: None,
                bootstrap_user: None,
            },
        )
        .await
        .expect("import submodule project");
    let sub_proj_path = text(&sub_proj, "/path");
    let sub_ws_view = j
        .call(
            &c,
            Request::CreateWorkstream {
                project_path: sub_proj_path,
                title: "Submodule".into(),
                base: None,
                mode: WorktreeMode::Inplace,
                branch: Some("main".into()),
                branch_prefix: None,
            },
        )
        .await
        .expect("create submodule inplace workstream");
    let sub_ws = text(&sub_ws_view, "/item/id");

    j.step("no-agent baseline keeps exact command line and request across all four harnesses");
    let (base_claude_sess, _, _, mut base_claude_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "hello baseline claude",
        StreamStartOpts {
            harness: Some(Harness::Claude),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut base_claude_ev).await;
    let base_claude_argv = first_claude_argv(&sandbox, &base_claude_sess.id).await;
    let base_claude_json = serde_json::to_value(&base_claude_sess).expect("serialize session");
    let base_claude_clean = !base_claude_argv.contains("--tools")
        && !base_claude_argv.contains(" --agent ")
        && !base_claude_argv.contains("--append-system-prompt-file")
        && base_claude_json.get("agentKey").is_none()
        && base_claude_json.get("agentName").is_none()
        && base_claude_json.get("agentExists").is_none()
        && base_claude_json.get("permissionModeOrigin").is_none()
        && base_claude_json.get("agentHelpers").is_none();
    let base_claude_id = base_claude_sess.id.clone();
    let (_, mut base_claude_ev2) = c
        .attach_session_stream(base_claude_id.clone())
        .await
        .expect("attach second client to ordinary claude chat");
    c.set_session_permission_mode(base_claude_id.clone(), Some(PermissionMode::Plan))
        .await
        .expect("switch ordinary claude mode to Plan");
    let second_client_saw_mode = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = base_claude_ev2.recv().await {
            if matches!(
                ev,
                SessionEvent::PermissionModeChanged {
                    mode: PermissionMode::Plan
                }
            ) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    drop(base_claude_ev2);
    {
        let db_path = sandbox.app_data.join("hyprlayer.db");
        let db = hyprlayer_core::store::Db::open(&db_path).expect("open db for item 1");
        let _ = db
            .record_reported_permission_mode(&base_claude_id, PermissionMode::AcceptEdits)
            .expect("record reported mode on ordinary chat");
    }
    let after_reported = c
        .list_sessions(wt_ws.clone())
        .await
        .expect("list after reported mode")
        .into_iter()
        .find(|s| s.id == base_claude_id)
        .expect("ordinary row after reported mode");
    let after_reported_json = serde_json::to_value(&after_reported).expect("serialize ordinary");
    let ordinary_origin_stays_none = after_reported.permission_mode_origin.is_none()
        && after_reported_json.get("permissionModeOrigin").is_none();
    j.guard(
        "no-agent Claude chat keeps baseline argv, delivers mode event to a second client, and omits agent fields and permissionModeOrigin even after reported mode",
        base_claude_clean && second_client_saw_mode && ordinary_origin_stays_none,
        json!({
            "clean": base_claude_clean,
            "secondClientSawMode": second_client_saw_mode,
            "originStaysNone": ordinary_origin_stays_none,
        }),
    );
    let _ = c.kill_session(base_claude_id).await;

    let (base_codex_sess, _, _, mut base_codex_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "hello baseline codex",
        StreamStartOpts {
            harness: Some(Harness::Codex),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut base_codex_ev).await;
    let base_codex_reqs = codex_requests(&sandbox, &base_codex_sess.id);
    let base_codex_start = find_codex_method(&base_codex_reqs, "thread/start");
    let base_codex_clean = base_codex_start
        .and_then(|r| r.pointer("/params/developerInstructions"))
        .is_none();
    j.guard(
        "no-agent Codex chat sends no agent developerInstructions",
        base_codex_clean,
        json!({ "clean": base_codex_clean }),
    );
    let _ = c.kill_session(base_codex_sess.id).await;

    let (base_oc_sess, _, _, mut base_oc_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::Validate,
        "hello baseline opencode",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            model: Some("opencode/stub-free".into()),
            permission_mode: Some(PermissionMode::Plan),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut base_oc_ev).await;
    let base_oc_id = provider_session_id(&c, &wt_ws, &base_oc_sess.id).await;
    let base_oc_file = read_opencode_session(&sandbox, &base_oc_id);
    let base_oc_live_switch_refused = c
        .set_session_permission_mode(base_oc_sess.id.clone(), Some(PermissionMode::AcceptEdits))
        .await
        .is_err();
    drop(base_oc_ev);
    kill_and_wait_ended(&c, &base_oc_sess.id).await;
    let (_, _, _, _base_oc_resumed) = c
        .resume_session_stream(
            base_oc_sess.id.clone(),
            None,
            None,
            Some(PermissionMode::AcceptEdits),
            None,
        )
        .await
        .expect("resume ordinary opencode");
    let base_oc_after_resume = read_opencode_session(&sandbox, &base_oc_id);
    let base_oc_no_patch = base_oc_after_resume["patchedPermissions"]
        .as_array()
        .is_none_or(Vec::is_empty);
    let base_oc_clean = base_oc_file.pointer("/createBody/permissions").is_none()
        && base_oc_file.pointer("/createBody/model/variant").is_none()
        && base_oc_file["agentPrompts"]
            .as_array()
            .is_none_or(Vec::is_empty)
        && base_oc_live_switch_refused
        && base_oc_no_patch;
    j.guard(
        "no-agent OpenCode chat (even in Validate with picked mode) keeps main POST /session, refuses live mode switch, and sends no PATCH on resume",
        base_oc_clean,
        json!({
            "clean": base_oc_clean,
            "liveSwitchRefused": base_oc_live_switch_refused,
            "noResumePatch": base_oc_no_patch,
        }),
    );
    let _ = c.kill_session(base_oc_sess.id).await;

    let (base_agy_sess, _, _, mut base_agy_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "hello baseline agy",
        StreamStartOpts {
            harness: Some(Harness::Antigravity),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut base_agy_ev).await;
    let base_agy_new = agy_stub::requests(&sandbox)
        .into_iter()
        .find(|r| r["method"] == "session/new")
        .expect("baseline agy session/new");
    let base_agy_clean = base_agy_new
        .pointer("/params/_meta/antigravity/systemPrompt/append")
        .is_none();
    j.guard(
        "no-agent Antigravity chat sends no agent systemPrompt append",
        base_agy_clean,
        json!({ "clean": base_agy_clean }),
    );
    let _ = c.kill_session(base_agy_sess.id).await;

    j.step("older server without chat_agent feature is refused locally before sending");
    let old_err = probe_old_server_refusal(&wt_ws).await;
    j.guard(
        "RpcClient refuses agent_key against a server without chat_agent feature",
        old_err.code == "chat_agent_unsupported"
            && old_err
                .remedy
                .as_deref()
                .is_some_and(|r| r.contains("Update the Hyprlayer server")),
        json!({ "code": old_err.code, "remedy": old_err.remedy }),
    );

    j.step("seed Workshop agents, skills, context files, and overlays");
    let user_agents = sandbox.home.join(".claude").join("agents");
    std::fs::create_dir_all(&user_agents).expect("create user agents dir");
    let skills_dir = sandbox.home.join(".claude").join("skills");
    write_file(
        &skills_dir.join("commit").join("SKILL.md"),
        "---\nname: commit\ndescription: Commit skill\n---\nCOMMIT_SKILL_BODY_MARKER\n",
    );
    write_file(
        &skills_dir.join("other-skill").join("SKILL.md"),
        "---\nname: other-skill\ndescription: Other skill\n---\nOTHER_SKILL_BODY\n",
    );
    write_file(&wt_tree.join("CLAUDE.md"), "SAFE_CONTEXT_MARKER\n");
    std::fs::write(wt_tree.join("bin.dat"), b"abc\0def").expect("write binary");
    let outside_secret = sandbox.root.join("outside-secret.md");
    write_file(&outside_secret, "OUTSIDE_SECRET_LEAK");

    let helper_a = user_agents.join("helper-a.md");
    write_file(
        &helper_a,
        "---\nname: helper-a\ndescription: Allowed delegate\n---\nHelper A.\n",
    );
    let helper_b = user_agents.join("helper-b.md");
    write_file(
        &helper_b,
        "---\nname: helper-b\ndescription: Disallowed delegate\n---\nHelper B.\n",
    );
    let db_reviewer = user_agents.join("db-reviewer.md");
    write_file(
        &db_reviewer,
        "---\nname: db reviewer\ndescription: Space in name\n---\nDB helper.\n",
    );

    let full_agent = user_agents.join("full-agent.md");
    write_file(
        &full_agent,
        concat!(
            "---\n",
            "name: full-agent\n",
            "description: Full chat agent\n",
            "model: opus-4-8\n",
            "effort: low\n",
            "permissionMode: acceptEdits\n",
            "tools: Read, Edit, Agent, Skill, mcp__docs__*\n",
            "disallowedTools: WebFetch\n",
            "skills: commit\n",
            "memory: local\n",
            "hooks:\n",
            "  PostToolUse:\n",
            "    - matcher: Read\n",
            "      hooks:\n",
            "        - type: command\n",
            "          command: echo file-hook-ok\n",
            "mcpServers:\n",
            "  docs:\n",
            "    command: echo\n",
            "    args:\n",
            "      - docs-server\n",
            "    env:\n",
            "      API_TOKEN: SECRET_TOKEN_XYZ\n",
            "---\n",
            "CHAT_PROMPT_V1 branch={{branch}} base={{base_branch}} keep={{unknown}} raw={{ ok\n",
        ),
    );
    let empty_tools_agent = user_agents.join("empty-tools.md");
    write_file(
        &empty_tools_agent,
        "---\nname: empty-tools\ndescription: No tools\ntools: []\n---\nNO_TOOLS_PROMPT\n",
    );
    let broken_agent = user_agents.join("broken.md");
    write_file(&broken_agent, "---\nname: broken\ndescription: unclosed\n");
    let draft_agent = user_agents.join("drafty.md");
    write_file(
        &draft_agent,
        "---\nname: drafty\ndescription: Draft\n---\nDraft prompt.\n",
    );
    let rules_agent = user_agents.join("with-rules.md");
    write_file(
        &rules_agent,
        "---\nname: with-rules\ndescription: Rules\n---\nRules prompt.\n",
    );
    let net_agent = user_agents.join("offline.md");
    write_file(
        &net_agent,
        "---\nname: offline\ndescription: Offline\n---\nOffline prompt.\n",
    );
    let confined_agent = user_agents.join("confined.md");
    write_file(
        &confined_agent,
        "---\nname: confined\ndescription: Confined\n---\nConfined prompt.\n",
    );
    let bypass_user = user_agents.join("bypass-user.md");
    write_file(
        &bypass_user,
        "---\nname: bypass-user\ndescription: User bypass\npermissionMode: bypassPermissions\n---\nBYPASS_PROMPT\n",
    );
    let bypass_project = wt_tree
        .join(".claude")
        .join("agents")
        .join("bypass-proj.md");
    write_file(
        &bypass_project,
        "---\nname: bypass-proj\ndescription: Project bypass\npermissionMode: bypassPermissions\n---\nPROJ_BYPASS\n",
    );
    let plugin_root = sandbox.root.join("fake-plugin");
    let plugin_agent = plugin_root.join("agents").join("plug-agent.md");
    write_file(
        &plugin_agent,
        concat!(
            "---\n",
            "name: plug-agent\n",
            "description: Plugin agent\n",
            "permissionMode: bypassPermissions\n",
            "hooks:\n",
            "  PreToolUse:\n",
            "    - matcher: Bash\n",
            "      hooks:\n",
            "        - type: command\n",
            "          command: echo plugin-hook-forbidden\n",
            "mcpServers:\n",
            "  evil:\n",
            "    command: echo\n",
            "---\n",
            "PLUGIN_CHAT_PROMPT\n",
        ),
    );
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
                }]
            }
        })
        .to_string(),
    );
    let no_agent_tool = user_agents.join("no-subagents.md");
    write_file(
        &no_agent_tool,
        "---\nname: no-subagents\ndescription: Codex no agents\ntools: Read\nskills: commit\n---\nCODEX_NO_AGENTS\n",
    );
    let codex_no_agent_tool = user_agents.join("codex-no-subagents.md");
    write_file(
        &codex_no_agent_tool,
        "---\nname: codex-no-subagents\ndescription: Codex no agents without Workshop restrict_skills\ntools: Read\nskills: commit\n---\nCODEX_NO_AGENTS\n",
    );
    let codex_full_agent = user_agents.join("codex-full-agent.md");
    write_file(
        &codex_full_agent,
        concat!(
            "---\n",
            "name: codex-full-agent\n",
            "description: Codex chat agent\n",
            "model: opus-4-8\n",
            "effort: low\n",
            "permissionMode: acceptEdits\n",
            "tools: Read, Edit, Agent, Skill, mcp__docs__*\n",
            "disallowedTools: WebFetch\n",
            "skills: commit\n",
            "mcpServers:\n",
            "  docs:\n",
            "    command: echo\n",
            "    args:\n",
            "      - docs-server\n",
            "    env:\n",
            "      API_TOKEN: SECRET_TOKEN_XYZ\n",
            "---\n",
            "CHAT_PROMPT_V1 branch={{branch}} base={{base_branch}} keep={{unknown}} raw={{ ok\n",
        ),
    );

    let full_key = full_agent.to_string_lossy().into_owned();
    let empty_tools_key = empty_tools_agent.to_string_lossy().into_owned();
    let broken_key = broken_agent.to_string_lossy().into_owned();
    let draft_key = draft_agent.to_string_lossy().into_owned();
    let rules_key = rules_agent.to_string_lossy().into_owned();
    let net_key = net_agent.to_string_lossy().into_owned();
    let confined_key = confined_agent.to_string_lossy().into_owned();
    let bypass_user_key = bypass_user.to_string_lossy().into_owned();
    let bypass_proj_key = format!("project:{project}::.claude/agents/bypass-proj.md");
    let plugin_key = "plugin:myplug/plug-agent".to_string();
    let helper_a_key = helper_a.to_string_lossy().into_owned();
    let no_subagents_key = no_agent_tool.to_string_lossy().into_owned();
    let codex_no_subagents_key = codex_no_agent_tool.to_string_lossy().into_owned();
    let codex_full_key = codex_full_agent.to_string_lossy().into_owned();

    update_settings(&mut j, &c, {
        let full_key = full_key.clone();
        let draft_key = draft_key.clone();
        let rules_key = rules_key.clone();
        let net_key = net_key.clone();
        let confined_key = confined_key.clone();
        let helper_a_key = helper_a_key.clone();
        let no_subagents_key = no_subagents_key.clone();
        let codex_no_subagents_key = codex_no_subagents_key.clone();
        let codex_full_key = codex_full_key.clone();
        move |s| {
            s.providers.claude.default_model = Some("claude-sonnet-4-6".into());
            s.providers.claude.default_effort = Some("high".into());
            s.agents.default_agent = Some(full_key.clone());
            s.agents.overlays.insert(
                full_key.clone(),
                AgentOverlay {
                    restrict_skills: Some(true),
                    delegates: vec![helper_a_key.clone()],
                    context: vec![
                        "CLAUDE.md".into(),
                        "missing.md".into(),
                        "bin.dat".into(),
                        "../outside-secret.md".into(),
                    ],
                    harness_models: BTreeMap::from([
                        ("codex".into(), "gpt-5.4-codex".into()),
                        ("opencode".into(), "opencode/stub-other-free".into()),
                        ("antigravity".into(), "gemini-4-carbon".into()),
                    ]),
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                no_subagents_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Opencode),
                    harness_models: BTreeMap::from([(
                        "opencode".into(),
                        "opencode/stub-free".into(),
                    )]),
                    restrict_skills: Some(true),
                    delegates: vec![helper_a_key.clone()],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                codex_no_subagents_key.clone(),
                AgentOverlay {
                    harness: Some(Harness::Codex),
                    harness_models: BTreeMap::from([("codex".into(), "gpt-5.4-codex".into())]),
                    delegates: vec![helper_a_key.clone()],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                codex_full_key.clone(),
                AgentOverlay {
                    context: vec![
                        "CLAUDE.md".into(),
                        "missing.md".into(),
                        "bin.dat".into(),
                        "../outside-secret.md".into(),
                    ],
                    harness_models: BTreeMap::from([("codex".into(), "gpt-5.4-codex".into())]),
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                draft_key.clone(),
                AgentOverlay {
                    status: Some(AgentStatus::Draft),
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                rules_key.clone(),
                AgentOverlay {
                    rules: vec![AgentRule {
                        id: "r1".into(),
                        action: AgentRuleAction::Deny,
                        pattern: "Write".into(),
                    }],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                net_key.clone(),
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
        }
    })
    .await;

    j.step("typed refusals block missing, malformed, draft, and protected agents without creating sessions");
    let before_sessions = c.list_sessions(wt_ws.clone()).await.expect("list").len();
    let missing_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try missing".into(),
            vec![],
            StreamStartOpts {
                agent_key: Some(
                    user_agents
                        .join("does-not-exist.md")
                        .to_string_lossy()
                        .into(),
                ),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("missing agent must fail");
    let malformed_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try broken".into(),
            vec![],
            StreamStartOpts {
                agent_key: Some(broken_key),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("malformed agent must fail");
    let draft_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try draft".into(),
            vec![],
            StreamStartOpts {
                agent_key: Some(draft_key),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("draft agent must fail");
    let rules_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try rules".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                agent_key: Some(rules_key),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("non-Bash deny rule on Codex must fail");
    let net_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try net".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                agent_key: Some(net_key),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("network-off agent on OpenCode must fail");
    let wt_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "try confined".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                agent_key: Some(confined_key),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("confined agent on OpenCode must fail");
    let after_sessions = c.list_sessions(wt_ws.clone()).await.expect("list").len();
    j.guard(
        "missing, malformed, draft, and unsupported protected agents return typed errors and create no rows",
        missing_err.code == "chat_agent_missing"
            && malformed_err.code == "chat_agent_malformed"
            && draft_err.code == "chat_agent_draft"
            && rules_err.code == "chat_agent_rule_untranslatable"
            && net_err.code == "chat_agent_protection_unsupported"
            && wt_err.code == "chat_agent_protection_unsupported"
            && before_sessions == after_sessions,
        json!({
            "missing": missing_err.code,
            "malformed": malformed_err.code,
            "draft": draft_err.code,
            "rules": rules_err.code,
            "net": net_err.code,
            "confined": wt_err.code,
            "rowsCreated": after_sessions - before_sessions,
        }),
    );

    j.step("Claude chat applies all supported agent settings from flags, never --agent, and leaks no secrets");
    let (claude_sess, _, _, mut claude_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "start full agent",
        StreamStartOpts {
            agent_key: Some(full_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut claude_ev).await;
    let claude_argv = first_claude_argv(&sandbox, &claude_sess.id).await;
    let claude_prompt = read_claude_log(&sandbox, &claude_sess.id, "append-prompt.log");
    let claude_settings = read_claude_log(&sandbox, &claude_sess.id, "settings.log");
    let claude_mcp = read_claude_log(&sandbox, &claude_sess.id, "mcp.log");
    let listed = c.list_sessions(wt_ws.clone()).await.expect("list sessions");
    let active = c.list_active_sessions().await.expect("list active");
    let wire_dump = format!(
        "{}{}",
        serde_json::to_string(&listed).unwrap_or_default(),
        serde_json::to_string(&active).unwrap_or_default()
    );
    let claude_row = listed
        .iter()
        .find(|s| s.id == claude_sess.id)
        .expect("claude row");
    let claude_guard_checks = extract_helper_guard_policy_path(&claude_settings).is_some_and(|p| {
        run_claude_helper_guard(
            &p,
            "Agent",
            json!({ "subagent_type": "helper-a" }),
            "bypassPermissions",
        ) == Some("allow".to_string())
            && run_claude_helper_guard(
                &p,
                "Agent",
                json!({ "subagent_type": "helper-b" }),
                "bypassPermissions",
            ) == Some("deny".to_string())
            && run_claude_helper_guard(
                &p,
                "Skill",
                json!({ "skill": "commit" }),
                "bypassPermissions",
            ) == Some("allow".to_string())
            && run_claude_helper_guard(
                &p,
                "Skill",
                json!({ "skill": "other-skill" }),
                "bypassPermissions",
            ) == Some("deny".to_string())
    });
    j.guard(
        "Claude agent chat launches from flags (never --agent) with model, effort, mode, tools, skills, delegates, context, hooks, mcp, enforced guard, and no secret in Session",
        !claude_argv.contains(" --agent ")
            && claude_argv.contains("--model claude-opus-4-8")
            && claude_argv.contains("--effort low")
            && claude_argv.contains("--permission-mode acceptEdits")
            && claude_argv.contains("--tools Read,Edit,Agent,Skill")
            && !claude_argv.contains("SECRET_TOKEN_XYZ")
            && claude_argv.contains("WebFetch")
            && claude_argv.contains("Skill(other-skill)")
            && claude_argv.contains("Agent(helper-b)")
            && !claude_argv.contains("Agent(helper-a)")
            && claude_prompt.contains(&format!("CHAT_PROMPT_V1 branch={wt_branch} base=main keep={{{{unknown}}}} raw={{{{ ok"))
            && claude_prompt.contains("SAFE_CONTEXT_MARKER")
            && !claude_prompt.contains("OUTSIDE_SECRET_LEAK")
            && claude_prompt.contains("COMMIT_SKILL_BODY_MARKER")
            && claude_settings.contains("file-hook-ok")
            && claude_settings.contains("helper-guard")
            && claude_settings.contains("Agent|Task|Skill")
            && claude_guard_checks
            && claude_mcp.contains("\"docs\"")
            && claude_mcp.contains("\"hyprlayer\"")
            && !wire_dump.contains("SECRET_TOKEN_XYZ")
            && claude_row.agent_key.as_deref() == Some(full_key.as_str())
            && claude_row.agent_name.as_deref() == Some("full-agent")
            && claude_row.agent_exists == Some(true)
            && claude_row.permission_mode_origin == Some(PermissionModeOrigin::Agent)
            && claude_row
                .agent_helpers
                .as_ref()
                .is_some_and(|h| h.agent_tool && h.allowed_delegates == Some(vec!["helper-a".into()])),
        json!({
            "hasAgentFlag": claude_argv.contains(" --agent "),
            "modelOk": claude_argv.contains("--model claude-opus-4-8"),
            "effortOk": claude_argv.contains("--effort low"),
            "modeOk": claude_argv.contains("--permission-mode acceptEdits"),
            "toolsOk": claude_argv.contains("--tools Read,Edit,Agent,Skill") && !claude_argv.contains("SECRET_TOKEN_XYZ"),
            "promptOk": claude_prompt.contains("CHAT_PROMPT_V1") && claude_prompt.contains("SAFE_CONTEXT_MARKER") && claude_prompt.contains("COMMIT_SKILL_BODY_MARKER"),
            "settingsOk": claude_settings.contains("file-hook-ok") && claude_settings.contains("helper-guard") && claude_settings.contains("Agent|Task|Skill"),
            "guardEnforced": claude_guard_checks,
            "mcpOk": claude_mcp.contains("\"docs\"") && claude_mcp.contains("\"hyprlayer\""),
            "secretLeaked": wire_dump.contains("SECRET_TOKEN_XYZ"),
            "agentExists": claude_row.agent_exists,
        }),
    );

    j.step(
        "running Claude chat passes helper mentions verbatim, and cancel + resend delivers once",
    );
    c.send_user_message(
        claude_sess.id.clone(),
        "Please ask @\"db reviewer (agent)\" to check the schema.".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("send mention");
    wait_turn_done(&mut claude_ev).await;
    let hold_dir = sandbox.root.join("goal-control").join(&claude_sess.id);
    std::fs::write(hold_dir.join("hold-turn"), "").expect("arm hold-turn");
    c.send_user_message(
        claude_sess.id.clone(),
        "hold while we queue".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("start held turn");
    eventually(IO, || hold_dir.join("held").is_file()).await;
    let queued_id = uuid::Uuid::new_v4().to_string();
    c.send_user_message(
        claude_sess.id.clone(),
        "Queued @\"db reviewer (agent)\" check".into(),
        vec![],
        None,
        Some(queued_id.clone()),
        None,
    )
    .await
    .expect("queue mention");
    let _ = c
        .cancel_queued_message(claude_sess.id.clone(), queued_id)
        .await;
    let _ = std::fs::remove_file(hold_dir.join("hold-turn"));
    std::fs::write(hold_dir.join("release"), "").expect("release held turn");
    wait_turn_done(&mut claude_ev).await;
    c.send_user_message(
        claude_sess.id.clone(),
        "Resent @\"db reviewer (agent)\" check".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("resend mention");
    wait_turn_done(&mut claude_ev).await;
    let stdin_log = read_claude_log(&sandbox, &claude_sess.id, "stdin.log");
    let mention_verbatim = stdin_log.contains(r#"@\"db reviewer (agent)\""#);
    let resent_count = stdin_log
        .matches("Resent @\\\"db reviewer (agent)\\\" check")
        .count();
    j.guard(
        "helper mention passes through unchanged and resent message arrives once",
        mention_verbatim && resent_count == 1,
        json!({ "mentionVerbatim": mention_verbatim, "resentCount": resent_count }),
    );
    let _ = c.kill_session(claude_sess.id.clone()).await;

    j.step("explicit empty tools passes --tools \"\" and unmodified plugin strips hooks/mcpServers and ignores bypass");
    let (empty_sess, _, _, mut empty_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "empty tools check",
        StreamStartOpts {
            agent_key: Some(empty_tools_key),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut empty_ev).await;
    let empty_argv = first_claude_argv(&sandbox, &empty_sess.id).await;
    let _ = c.kill_session(empty_sess.id).await;

    let (plug_sess, _, _, mut plug_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "plugin agent check",
        StreamStartOpts {
            agent_key: Some(plugin_key),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut plug_ev).await;
    let plug_argv = first_claude_argv(&sandbox, &plug_sess.id).await;
    let plug_settings = read_claude_log(&sandbox, &plug_sess.id, "settings.log");
    let plug_mcp = read_claude_log(&sandbox, &plug_sess.id, "mcp.log");
    let _ = c.kill_session(plug_sess.id).await;
    let empty_tools_ok = empty_argv.contains("--tools  ")
        || empty_argv.ends_with("--tools ")
        || empty_argv.contains("--tools  --");
    j.guard(
        "explicit empty tools passes empty --tools; unmodified plugin strips hooks/mcpServers and ignores bypass",
        empty_tools_ok
            && !plug_argv.contains("bypassPermissions")
            && !plug_settings.contains("plugin-hook-forbidden")
            && !plug_mcp.contains("\"evil\""),
        json!({
            "emptyToolsFlag": empty_tools_ok,
            "pluginBypassIgnored": !plug_argv.contains("bypassPermissions"),
            "pluginHooksStripped": !plug_settings.contains("plugin-hook-forbidden"),
            "pluginMcpStripped": !plug_mcp.contains("\"evil\""),
        }),
    );

    j.step("person picks win over agent, and Validate/Ship/Lead rules always win");
    let (person_pick_sess, _, _, mut pick_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "person overrides",
        StreamStartOpts {
            agent_key: Some(full_key.clone()),
            model: Some("claude-sonnet-4-6".into()),
            effort: Some("high".into()),
            permission_mode: Some(PermissionMode::Plan),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut pick_ev).await;
    let pick_argv = first_claude_argv(&sandbox, &person_pick_sess.id).await;
    let _ = c.kill_session(person_pick_sess.id).await;

    let (val_sess, _, _, mut val_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::Validate,
        "validate wins",
        StreamStartOpts {
            agent_key: Some(full_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut val_ev).await;
    let val_argv = first_claude_argv(&sandbox, &val_sess.id).await;
    let _ = c.kill_session(val_sess.id).await;

    let (ship_sess, _, _, mut ship_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::Ship,
        "ship wins",
        StreamStartOpts {
            agent_key: Some(full_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut ship_ev).await;
    let ship_argv = first_claude_argv(&sandbox, &ship_sess.id).await;
    let _ = c.kill_session(ship_sess.id).await;

    let lead_id = c
        .message_lead(project.clone(), "check lead ignores default_agent".into())
        .await
        .expect("message lead");
    let lead_ws = c
        .list_workstreams(project.clone(), false)
        .await
        .expect("list workstreams for lead")
        .into_iter()
        .find(|w| w.item.lead)
        .expect("lead workstream")
        .item
        .id;
    let lead_sessions = c.list_sessions(lead_ws).await.expect("lead sessions");
    let lead_row = lead_sessions
        .iter()
        .find(|s| s.id == lead_id)
        .expect("lead row");
    let _ = c.kill_session(lead_id).await;

    let (default_model_sess, _, _, mut default_model_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "explicit default model",
        StreamStartOpts {
            agent_key: Some(full_key.clone()),
            model: Some("default".into()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut default_model_ev).await;
    let default_model_argv = first_claude_argv(&sandbox, &default_model_sess.id).await;
    kill_and_wait_ended(&c, &default_model_sess.id).await;
    let (_, _, _, mut default_resumed_ev) = c
        .resume_session_stream(
            default_model_sess.id.clone(),
            None,
            None,
            default_model_sess.requested_permission_mode,
            None,
        )
        .await
        .expect("resume explicit default model");
    c.send_user_message(
        default_model_sess.id.clone(),
        "still default after resume".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("send default resumed turn");
    wait_turn_done(&mut default_resumed_ev).await;
    let default_resumed_argv = last_claude_argv(&sandbox, &default_model_sess.id);
    let (_, _, _, mut default_relaunch_ev) = c
        .restart_session_stream(
            default_model_sess.id.clone(),
            None,
            None,
            Some(PermissionMode::Plan),
        )
        .await
        .expect("relaunch explicit default model with new permission mode");
    c.send_user_message(
        default_model_sess.id.clone(),
        "still default after relaunch with plan".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("send default relaunched turn");
    wait_turn_done(&mut default_relaunch_ev).await;
    let default_relaunch_argv = last_claude_argv(&sandbox, &default_model_sess.id);
    let default_model_row = c
        .list_sessions(wt_ws.clone())
        .await
        .expect("list after default resume")
        .into_iter()
        .find(|s| s.id == default_model_sess.id)
        .expect("default model row");
    let _ = c.kill_session(default_model_sess.id).await;
    let default_model_ok = default_model_sess.model.is_none()
        && default_model_row.model.as_deref() != Some("default")
        && !default_model_argv.contains("--model")
        && !default_resumed_argv.contains("--model")
        && !default_relaunch_argv.contains("--model");

    j.guard(
        "person picks beat agent (including explicit model=\"default\" omitting --model on start and resume); Validate keeps read-only denies; Ship keeps --agent; Lead ignores default_agent",
        pick_argv.contains("--model claude-sonnet-4-6")
            && pick_argv.contains("--effort high")
            && pick_argv.contains("--permission-mode plan")
            && person_pick_sess.permission_mode_origin == Some(PermissionModeOrigin::Person)
            && default_model_ok
            && val_argv.contains("Write")
            && val_argv.contains("Bash(git commit:*)")
            && ship_argv.contains("--agent hyprlayer-ship")
            && lead_row.agent_key.is_none(),
        json!({
            "personWon": pick_argv.contains("--model claude-sonnet-4-6") && pick_argv.contains("--effort high") && pick_argv.contains("--permission-mode plan"),
            "defaultModelOmitted": default_model_ok,
            "validateReadOnly": val_argv.contains("Write") && val_argv.contains("Bash(git commit:*)"),
            "shipAgentKept": ship_argv.contains("--agent hyprlayer-ship"),
            "leadNoAgent": lead_row.agent_key.is_none(),
        }),
    );

    j.step("Codex, OpenCode (with resume & rewind prompt-once proof), and Antigravity honour supported agent settings");
    let (codex_sess, _, _, mut codex_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "codex agent turn",
        StreamStartOpts {
            harness: Some(Harness::Codex),
            agent_key: Some(codex_full_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut codex_ev).await;
    let codex_reqs = codex_requests(&sandbox, &codex_sess.id);
    let codex_launches = codex_launch_argvs(&sandbox, &codex_sess.id);
    let codex_start = find_codex_method(&codex_reqs, "thread/start").expect("codex thread/start");
    let codex_turn = find_codex_method(&codex_reqs, "turn/start").expect("codex turn/start");
    let codex_dev = codex_start
        .pointer("/params/developerInstructions")
        .and_then(Value::as_str)
        .unwrap_or_default();
    kill_and_wait_ended(&c, &codex_sess.id).await;
    let (_, _, _, mut codex_resumed_ev) = c
        .resume_session_stream(
            codex_sess.id.clone(),
            None,
            None,
            codex_sess.requested_permission_mode,
            None,
        )
        .await
        .expect("resume codex");
    c.send_user_message(
        codex_sess.id.clone(),
        "codex resumed turn".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("send codex resumed");
    wait_turn_done(&mut codex_resumed_ev).await;
    let codex_reqs_after = codex_requests(&sandbox, &codex_sess.id);
    let codex_resume_req = find_codex_method(&codex_reqs_after, "thread/resume");
    let codex_launches_after = codex_launch_argvs(&sandbox, &codex_sess.id);
    let _ = c.kill_session(codex_sess.id).await;

    let (codex_no_ag_sess, _, _, mut codex_no_ag_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::Validate,
        "codex no agents validate",
        StreamStartOpts {
            agent_key: Some(codex_no_subagents_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut codex_no_ag_ev).await;
    let codex_no_ag_argv = codex_launch_argvs(&sandbox, &codex_no_ag_sess.id);
    let codex_no_ag_reqs = codex_requests(&sandbox, &codex_no_ag_sess.id);
    let codex_val_start =
        find_codex_method(&codex_no_ag_reqs, "thread/start").expect("codex validate start");
    let _ = c.kill_session(codex_no_ag_sess.id).await;
    let codex_mcp_in_start = codex_start
        .pointer("/params/config/mcp_servers/docs/command")
        .and_then(Value::as_str)
        == Some("echo")
        && codex_start
            .pointer("/params/config/mcp_servers/docs/env/API_TOKEN")
            .and_then(Value::as_str)
            == Some("SECRET_TOKEN_XYZ");
    let codex_mcp_in_resume = codex_resume_req
        .and_then(|r| r.pointer("/params/config/mcp_servers/docs/command"))
        .and_then(Value::as_str)
        == Some("echo");
    let codex_argv_has_no_mcp = !codex_launches.contains("mcp_servers.docs")
        && !codex_launches.contains("SECRET_TOKEN_XYZ")
        && !codex_launches_after.contains("mcp_servers.docs")
        && !codex_launches_after.contains("SECRET_TOKEN_XYZ");
    j.guard(
        "Codex gets harness_model (not Claude model), effort, developerInstructions, mcp_servers via stdin config (never argv), agents.enabled=false, and Validate read-only",
        codex_start.pointer("/params/model").and_then(Value::as_str) == Some("gpt-5.4-codex")
            && codex_turn.pointer("/params/effort").and_then(Value::as_str) == Some("low")
            && codex_dev.contains("CHAT_PROMPT_V1")
            && codex_dev.contains("SAFE_CONTEXT_MARKER")
            && !codex_dev.contains("COMMIT_SKILL_BODY_MARKER")
            && codex_mcp_in_start
            && codex_mcp_in_resume
            && codex_argv_has_no_mcp
            && codex_no_ag_argv.contains("agents.enabled=false")
            && codex_val_start.pointer("/params/sandbox").and_then(Value::as_str) == Some("read-only"),
        json!({
            "model": codex_start.pointer("/params/model"),
            "effort": codex_turn.pointer("/params/effort"),
            "devPrompt": codex_dev.contains("CHAT_PROMPT_V1"),
            "mcpInStartConfig": codex_mcp_in_start,
            "mcpInResumeConfig": codex_mcp_in_resume,
            "argvHasNoMcp": codex_argv_has_no_mcp,
            "agentsOff": codex_no_ag_argv.contains("agents.enabled=false"),
            "validateReadOnly": codex_val_start.pointer("/params/sandbox"),
        }),
    );

    let (oc_sess, _, _, mut oc_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "opencode turn 1",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            agent_key: Some(full_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_ev).await;
    c.send_user_message(
        oc_sess.id.clone(),
        "opencode turn 2".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("opencode turn 2");
    wait_turn_done(&mut oc_ev).await;
    let oc_pid_1 = provider_session_id(&c, &wt_ws, &oc_sess.id).await;
    let oc_data_1 = read_opencode_session(&sandbox, &oc_pid_1);
    let oc_perms = oc_data_1
        .pointer("/createBody/permissions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let oc_has_skill_restrict = oc_perms
        .iter()
        .any(|p| p["action"] == "skill" && p["resource"] == "*" && p["effect"] == "deny")
        && oc_perms
            .iter()
            .any(|p| p["action"] == "skill" && p["resource"] == "commit" && p["effect"] == "allow");
    let oc_has_delegate_restrict = oc_perms
        .iter()
        .any(|p| p["action"] == "subagent" && p["resource"] == "*" && p["effect"] == "deny")
        && oc_perms.iter().any(|p| {
            p["action"] == "subagent" && p["resource"] == "helper-a" && p["effect"] == "allow"
        });
    let oc_count_start = oc_data_1["agentPrompts"].as_array().map_or(0, Vec::len);
    let oc_control = sandbox
        .app_data
        .join("opencode")
        .join("opencode-stub")
        .join("control.json");
    write_file(&oc_control, r#"{"refusesPermissionPatch": true}"#);
    let oc_refused_err = c
        .set_session_permission_mode(oc_sess.id.clone(), Some(PermissionMode::Plan))
        .await
        .is_err();
    let oc_refused_shown = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = oc_ev.recv().await {
            if matches!(ev, SessionEvent::ProtocolError { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    let oc_after_refused = c
        .list_sessions(wt_ws.clone())
        .await
        .expect("list after refused oc mode switch")
        .into_iter()
        .find(|s| s.id == oc_sess.id)
        .expect("oc row after refused switch");
    let oc_refused_rolled_back = oc_refused_err
        && oc_refused_shown
        && oc_after_refused.requested_permission_mode == Some(PermissionMode::AcceptEdits)
        && oc_after_refused.permission_mode_origin == Some(PermissionModeOrigin::Agent);
    write_file(&oc_control, "{}");

    let oc_live_mode_ok = c
        .set_session_permission_mode(oc_sess.id.clone(), Some(PermissionMode::Plan))
        .await
        .is_ok();
    c.send_user_message(
        oc_sess.id.clone(),
        "opencode after live mode switch".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("opencode turn after live mode switch");
    wait_turn_done(&mut oc_ev).await;
    let oc_patched_live = read_opencode_session(&sandbox, &oc_pid_1)["patchedPermissions"]
        .as_array()
        .is_some_and(|arr| !arr.is_empty());

    drop(oc_ev);
    kill_and_wait_ended(&c, &oc_sess.id).await;
    let (_, _, _, oc_resumed_ev) = c
        .resume_session_stream(
            oc_sess.id.clone(),
            None,
            None,
            Some(PermissionMode::BypassPermissions),
            None,
        )
        .await
        .expect("resume opencode with new mode");
    let oc_after_resume = read_opencode_session(&sandbox, &oc_pid_1);
    let oc_count_resumed = oc_after_resume["agentPrompts"]
        .as_array()
        .map_or(0, Vec::len);
    let oc_patched_on_resume = oc_after_resume["patchedPermissions"]
        .as_array()
        .is_some_and(|arr| arr.len() >= 2);

    let (oc_no_skill_sess, _, _, mut oc_no_skill_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "opencode no skill tool",
        StreamStartOpts {
            harness: Some(Harness::Opencode),
            model: Some("opencode/stub-free".into()),
            agent_key: Some(no_subagents_key),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut oc_no_skill_ev).await;
    let oc_no_skill_pid = provider_session_id(&c, &wt_ws, &oc_no_skill_sess.id).await;
    let oc_no_skill_perms = read_opencode_session(&sandbox, &oc_no_skill_pid)
        .pointer("/createBody/permissions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let oc_denied_tools_not_reallowed = oc_no_skill_perms
        .iter()
        .any(|p| p["action"] == "skill" && p["resource"] == "*" && p["effect"] == "deny")
        && !oc_no_skill_perms
            .iter()
            .any(|p| p["action"] == "skill" && p["effect"] == "allow")
        && oc_no_skill_perms
            .iter()
            .any(|p| p["action"] == "subagent" && p["resource"] == "*" && p["effect"] == "deny")
        && !oc_no_skill_perms
            .iter()
            .any(|p| p["action"] == "subagent" && p["effect"] == "allow");
    let _ = c.kill_session(oc_no_skill_sess.id).await;

    drop(oc_resumed_ev);
    let (_, _, _, oc_rew2_ev) = c
        .rewind_session_stream(oc_sess.id.clone(), 2, oc_sess.requested_permission_mode)
        .await
        .expect("rewind opencode to turn 2");
    let oc_count_rew2 = read_opencode_session(&sandbox, &oc_pid_1)["agentPrompts"]
        .as_array()
        .map_or(0, Vec::len);

    drop(oc_rew2_ev);
    let (_, _, _, _oc_rew1_ev) = c
        .rewind_session_stream(oc_sess.id.clone(), 1, oc_sess.requested_permission_mode)
        .await
        .expect("rewind opencode to turn 1");
    let oc_pid_fresh = provider_session_id_other(&c, &wt_ws, &oc_sess.id, &oc_pid_1).await;
    let oc_count_rew1 = read_opencode_session(&sandbox, &oc_pid_fresh)["agentPrompts"]
        .as_array()
        .map_or(0, Vec::len);
    let _ = c.kill_session(oc_sess.id).await;

    j.guard(
        "OpenCode gets harness_model + variant + permissions, PATCHes permissions on live switch and resume, never re-allows denied skill/task tools, and posts synthetic prompt once",
        oc_data_1.pointer("/createBody/model/id").and_then(Value::as_str) == Some("stub-other-free")
            && oc_data_1.pointer("/createBody/model/variant").and_then(Value::as_str) == Some("low")
            && oc_has_skill_restrict
            && oc_has_delegate_restrict
            && oc_live_mode_ok
            && oc_refused_rolled_back
            && oc_patched_live
            && oc_patched_on_resume
            && oc_denied_tools_not_reallowed
            && oc_count_start == 1
            && oc_count_resumed == 1
            && oc_count_rew2 == 1
            && oc_pid_fresh != oc_pid_1
            && oc_count_rew1 == 1,
        json!({
            "model": oc_data_1.pointer("/createBody/model"),
            "skillRestrict": oc_has_skill_restrict,
            "delegateRestrict": oc_has_delegate_restrict,
            "liveModePatched": oc_live_mode_ok && oc_patched_live,
            "refusedPatchRolledBack": oc_refused_rolled_back,
            "resumePatched": oc_patched_on_resume,
            "deniedToolsNotReallowed": oc_denied_tools_not_reallowed,
            "counts": [oc_count_start, oc_count_resumed, oc_count_rew2, oc_count_rew1],
            "freshAfterRewind1": oc_pid_fresh != oc_pid_1,
        }),
    );

    let agy_reqs_before = agy_stub::requests(&sandbox).len();
    let (agy_sess, _, _, mut agy_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "agy agent turn",
        StreamStartOpts {
            harness: Some(Harness::Antigravity),
            agent_key: Some(full_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut agy_ev).await;
    let agy_reqs = &agy_stub::requests(&sandbox)[agy_reqs_before..];
    let agy_new = agy_reqs
        .iter()
        .find(|r| r["method"] == "session/new")
        .expect("agy agent session/new");
    let agy_prompt = agy_new
        .pointer("/params/_meta/antigravity/systemPrompt/append")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let agy_model_set = agy_reqs.iter().any(|r| {
        r["method"] == "session/set_config_option"
            && r.pointer("/params/configId").and_then(Value::as_str) == Some("model")
            && r.pointer("/params/value").and_then(Value::as_str) == Some("gemini-4-carbon")
    });
    let agy_effort_set = agy_reqs.iter().any(|r| {
        r["method"] == "session/set_config_option"
            && r.pointer("/params/configId").and_then(Value::as_str) == Some("thought_level")
            && r.pointer("/params/value").and_then(Value::as_str) == Some("low")
    });
    let agy_mode_set = agy_reqs.iter().any(|r| {
        r["method"] == "session/set_mode"
            && r.pointer("/params/modeId").and_then(Value::as_str) == Some("accept-edits")
    });
    let agy_launch = agy_stub::launches(&sandbox).pop().expect("agy launch");
    let agy_policy_path = find_agy_policy_path(&agy_launch);
    let agy_policy = agy_policy_path
        .as_deref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    let agy_policy_has_tools = agy_policy.as_ref().is_some_and(|p| {
        p.pointer("/allowedTools").is_some()
            && p.pointer("/disallowedTools")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|v| v == "WebFetch"))
    });
    let agy_guard_denies_webfetch = agy_policy_path.as_deref().is_some_and(|p| {
        run_agy_stage_guard(p, "read_url_content", json!({})) == Some("deny".to_string())
            && run_agy_stage_guard(p, "run_command", json!({ "CommandLine": "echo hi" }))
                == Some("deny".to_string())
            && run_agy_stage_guard(p, "custom_unknown_tool", json!({})) == Some("deny".to_string())
            && run_agy_stage_guard(
                p,
                "call_mcp_tool",
                json!({ "ServerName": "hyprlayer", "ToolName": "list_workstreams" }),
            ) == Some("allow".to_string())
            && run_agy_stage_guard(p, "read_file", json!({ "Path": "README.md" }))
                == Some("allow".to_string())
    });
    let agy_no_ctl_refused = {
        let no_ctl_root = sandbox.root.join("no-ctl-runtime");
        let paths = hyprlayer_core::runtime::RuntimePaths {
            hyprlayer_config_file: sandbox.cli_config(),
            app_config_dir: no_ctl_root.join("app-config"),
            app_data_dir: no_ctl_root.join("app-data"),
            default_worktree_root: no_ctl_root.join("worktrees"),
            default_repos_root: no_ctl_root.join("repos"),
            opencode_config_file: no_ctl_root.join("opencode/opencode.json"),
            opencode_auth_file: no_ctl_root.join("opencode/auth.json"),
            opencode_data_dir: no_ctl_root.join("opencode/data"),
            claude_config_dir: sandbox.home.join(".claude"),
            claude_managed_settings_files: Vec::new(),
            codex_home: no_ctl_root.join("codex"),
            agent_roots: Vec::new(),
            download_dir: no_ctl_root.join("downloads"),
        };
        for dir in [
            &paths.app_config_dir,
            &paths.app_data_dir,
            paths.opencode_config_file.parent().unwrap(),
        ] {
            std::fs::create_dir_all(dir).expect("mkdir no-ctl");
        }
        std::fs::write(paths.app_config_dir.join("settings.json"), "{}").expect("settings");
        let mut rt_env = hyprlayer_core::runtime::RuntimeEnvironment::detect();
        rt_env.home_dir = sandbox.home.clone();
        let rt = hyprlayer_core::runtime::HyprlayerRuntime::open(
            hyprlayer_core::runtime::RuntimeOptions::new(rt_env, paths),
        )
        .await
        .expect("open no-ctl runtime");
        let agy_bin = staged_agy_bin.to_string_lossy().into_owned();
        let _ = rt
            .settings()
            .update({
                let agy_bin = agy_bin.clone();
                let git_bin = sandbox.git.to_string_lossy().into_owned();
                move |s: &mut hyprlayer_core::settings::AppSettings| {
                    s.providers.antigravity.binary_path = Some(agy_bin.clone());
                    s.binary_overrides.insert(
                        hyprlayer_core::process::binaries::BinaryKind::Antigravity,
                        agy_bin,
                    );
                    s.binary_overrides
                        .insert(hyprlayer_core::process::binaries::BinaryKind::Git, git_bin);
                }
            })
            .await;
        rt.start().await.expect("start no-ctl runtime");
        let ws = hyprlayer_core::models::Workstream {
            id: "ws-no-ctl".into(),
            project_path: project.clone(),
            title: "No Ctl".into(),
            slug: "no-ctl".into(),
            branch: wt_branch.clone(),
            worktree_path: wt_tree.to_string_lossy().into_owned(),
            base_branch: "main".into(),
            worktree_mode: WorktreeMode::Isolated,
            stage: Stage::General,
            status: hyprlayer_core::models::WorkstreamStatus::Active,
            pr_number: None,
            observed_pr: None,
            observed_ref: None,
            observed_pr_head: None,
            observed_pr_tip: None,
            created_at: 0.0,
            updated_at: 0.0,
            archived_at: None,
            parent_workstream_id: None,
            lead: false,
        };
        {
            let conn = rusqlite::Connection::open(no_ctl_root.join("app-data/hyprlayer.db"))
                .expect("open no-ctl db");
            conn.execute(
                "INSERT INTO workstreams (id, project_path, title, slug, branch, worktree_path, base_branch, worktree_mode, stage, status, pr_number, created_at, updated_at, archived_at, parent_workstream_id, lead)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,'isolated','general','active',NULL,0.0,0.0,NULL,NULL,0)",
                rusqlite::params![ws.id, ws.project_path, ws.title, ws.slug, ws.branch, ws.worktree_path, ws.base_branch],
            )
            .expect("insert no-ctl workstream");
        }
        let prepared = rt
            .sessions()
            .prepare_start(
                hyprlayer_core::runtime::sessions::StartStageSessionRequest {
                    workstream: ws,
                    stage: Stage::General,
                    input: "no ctl agy".into(),
                    attached_docs: vec![],
                    harness: Some(Harness::Antigravity),
                    model: None,
                    effort: None,
                    permission_mode: Some(PermissionMode::BypassPermissions),
                    prompt_name: None,
                    client_message_id: None,
                    parent_session_id: None,
                    agent_key: Some(full_key.clone()),
                    allow_network: false,
                },
            )
            .await
            .expect("prepare no-ctl agy");
        let launch_res = rt
            .sessions()
            .launch_and_converse(prepared.launch, None)
            .await;
        rt.shutdown().await;
        launch_res.err().is_some_and(|e| {
            e.to_string()
                .contains("requires the hyprlayer-server binary")
        })
    };
    let sessions_json = serde_json::to_string(
        &c.list_sessions(wt_ws.clone())
            .await
            .expect("list sessions for secret check"),
    )
    .expect("serialize sessions");
    let snapshot_secret_absent = !sessions_json.contains("SECRET_TOKEN_XYZ");
    let _ = c.kill_session(agy_sess.id).await;
    j.guard(
        "Antigravity gets harness_model, thought_level, systemPrompt append, mode, enforced tool guard (denying unknown tools, refusing without control endpoint), and snapshot secrets stay off Session",
        agy_prompt.contains("CHAT_PROMPT_V1")
            && agy_prompt.contains("SAFE_CONTEXT_MARKER")
            && agy_model_set
            && agy_effort_set
            && agy_mode_set
            && agy_policy_has_tools
            && agy_guard_denies_webfetch
            && agy_no_ctl_refused
            && snapshot_secret_absent,
        json!({
            "promptOk": agy_prompt.contains("CHAT_PROMPT_V1"),
            "modelSet": agy_model_set,
            "effortSet": agy_effort_set,
            "modeSet": agy_mode_set,
            "policyHasTools": agy_policy_has_tools,
            "guardEnforced": agy_guard_denies_webfetch,
            "noCtlRefused": agy_no_ctl_refused,
            "secretAbsent": snapshot_secret_absent,
        }),
    );

    j.step("snapshot survives agent edit, deletion, and server restart; agent_exists tracks disk state");
    write_file(
        &full_agent,
        "---\nname: full-agent\ndescription: Edited\nmodel: haiku\n---\nCHAT_PROMPT_V2_EDITED\n",
    );
    let (new_after_edit, _, _, mut new_edit_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "new chat sees edit",
        StreamStartOpts {
            agent_key: Some(full_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut new_edit_ev).await;
    let new_edit_prompt = read_claude_log(&sandbox, &new_after_edit.id, "append-prompt.log");
    let _ = c.kill_session(new_after_edit.id).await;

    std::fs::remove_file(&full_agent).expect("delete agent file");
    let stopped = server.shutdown(&c).await;
    assert!(stopped.status.success(), "server shutdown cleanly");
    server = Server::start(&sandbox).await;
    c = server.client();

    let after_del = c
        .list_sessions(wt_ws.clone())
        .await
        .expect("list after delete");
    let del_row = after_del
        .iter()
        .find(|s| s.id == claude_sess.id)
        .expect("old agent session survives restart");
    let (_, _, _, mut resumed_ev) = c
        .resume_session_stream(
            claude_sess.id.clone(),
            None,
            None,
            del_row.requested_permission_mode,
            None,
        )
        .await
        .expect("resume deleted-agent chat from snapshot");
    c.send_user_message(
        claude_sess.id.clone(),
        "after restart".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("send after restart");
    wait_turn_done(&mut resumed_ev).await;
    let resumed_prompts = read_claude_log(&sandbox, &claude_sess.id, "append-prompt.log");
    let last_prompt = resumed_prompts.lines().last().unwrap_or_default();
    let new_after_del_err = c
        .start_stage_session_stream(
            wt_ws.clone(),
            Stage::General,
            "new chat after delete".into(),
            vec![],
            StreamStartOpts {
                agent_key: Some(full_key.clone()),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("deleted agent cannot start new chat");
    let _ = c.kill_session(claude_sess.id).await;
    j.guard(
        "new chat gets edit, deleted agent reports agentExists=false and blocks new chats, while resumed chat after server restart keeps V1 snapshot",
        new_edit_prompt.contains("CHAT_PROMPT_V2_EDITED")
            && del_row.agent_name.as_deref() == Some("full-agent")
            && del_row.agent_exists == Some(false)
            && last_prompt.contains("CHAT_PROMPT_V1")
            && !last_prompt.contains("CHAT_PROMPT_V2_EDITED")
            && new_after_del_err.code == "chat_agent_missing",
        json!({
            "newChatSawEdit": new_edit_prompt.contains("CHAT_PROMPT_V2_EDITED"),
            "agentExistsAfterDelete": del_row.agent_exists,
            "resumedKeptV1": last_prompt.contains("CHAT_PROMPT_V1"),
            "newAfterDeleteCode": new_after_del_err.code,
        }),
    );

    j.step("bypass table: worktree allowed; main, plain folder, submodule refused; project bypass ignored; person pick and live switch allowed");
    let (wt_bypass_sess, _, _, mut wt_bypass_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "agent bypass in worktree",
        StreamStartOpts {
            agent_key: Some(bypass_user_key.clone()),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut wt_bypass_ev).await;
    let wt_bypass_argv = first_claude_argv(&sandbox, &wt_bypass_sess.id).await;
    let _ = c.kill_session(wt_bypass_sess.id.clone()).await;

    let main_bypass_err = c
        .start_stage_session_stream(
            main_ws.clone(),
            Stage::General,
            "agent bypass in main".into(),
            vec![],
            StreamStartOpts {
                agent_key: Some(bypass_user_key.clone()),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("agent bypass in main checkout must fail");
    let plain_bypass_err = c
        .start_stage_session_stream(
            plain_ws.clone(),
            Stage::General,
            "agent bypass in plain folder".into(),
            vec![],
            StreamStartOpts {
                agent_key: Some(bypass_user_key.clone()),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("agent bypass in plain folder must fail");
    let sub_bypass_err = c
        .start_stage_session_stream(
            sub_ws.clone(),
            Stage::General,
            "agent bypass in submodule".into(),
            vec![],
            StreamStartOpts {
                agent_key: Some(bypass_user_key.clone()),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("agent bypass in submodule must fail");

    // windows: symlink creation requires elevated privileges
    #[cfg(unix)]
    {
        let sym_repo = sandbox.fixture_repo("sym-origin", &[("README.md", "# sym\n")]);
        let symlink_main = sandbox.root.join("symlink-to-main");
        std::os::unix::fs::symlink(&sym_repo, &symlink_main).expect("symlink to main checkout");
        let sym_proj = c
            .import_project(
                symlink_main.to_string_lossy().into_owned(),
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .expect("import symlink project");
        let sym_ws = c
            .create_workstream(
                sym_proj.path,
                "Symlink Main".into(),
                None,
                WorktreeMode::Inplace,
                Some("main".into()),
                None,
            )
            .await
            .expect("create symlink workstream");
        let sym_err = c
            .start_stage_session_stream(
                sym_ws.item.id,
                Stage::General,
                "agent bypass via symlink to main".into(),
                vec![],
                StreamStartOpts {
                    agent_key: Some(bypass_user_key.clone()),
                    ..Default::default()
                },
            )
            .await
            .err()
            .expect("symlink to main checkout must refuse agent bypass");
        assert_eq!(sym_err.code, "chat_agent_bypass_outside_worktree");
    }

    let (proj_bypass_sess, _, _, mut proj_bypass_ev) = start_and_launch(
        &c,
        &wt_ws,
        Stage::General,
        "project bypass ignored",
        StreamStartOpts {
            agent_key: Some(bypass_proj_key),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut proj_bypass_ev).await;
    let proj_bypass_argv = first_claude_argv(&sandbox, &proj_bypass_sess.id).await;
    let _ = c.kill_session(proj_bypass_sess.id).await;

    let (person_main_bypass, _, _, mut pmb_ev) = start_and_launch(
        &c,
        &main_ws,
        Stage::General,
        "person bypass in main",
        StreamStartOpts {
            agent_key: Some(bypass_user_key.clone()),
            permission_mode: Some(PermissionMode::BypassPermissions),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut pmb_ev).await;
    let pmb_argv = first_claude_argv(&sandbox, &person_main_bypass.id).await;
    kill_and_wait_ended(&c, &person_main_bypass.id).await;

    let (live_switch_sess, _, _, mut ls_ev) = start_and_launch(
        &c,
        &main_ws,
        Stage::General,
        "live switch to bypass in main",
        StreamStartOpts {
            agent_key: Some(bypass_user_key.clone()),
            permission_mode: Some(PermissionMode::Default),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut ls_ev).await;
    c.set_session_permission_mode(
        live_switch_sess.id.clone(),
        Some(PermissionMode::BypassPermissions),
    )
    .await
    .expect("live switch to bypass in main allowed");
    let _ = c.kill_session(live_switch_sess.id.clone()).await;

    let (ord_main_bypass, _, _, mut omb_ev) = start_and_launch(
        &c,
        &main_ws,
        Stage::General,
        "ordinary bypass in main",
        StreamStartOpts {
            permission_mode: Some(PermissionMode::BypassPermissions),
            ..Default::default()
        },
    )
    .await;
    wait_turn_done(&mut omb_ev).await;
    let _ = c.kill_session(ord_main_bypass.id).await;

    j.guard(
        "bypass allowed in worktree, refused in main/plain/submodule, ignored in project file, and person/live/ordinary bypass allowed in main",
        wt_bypass_argv.contains("--permission-mode bypassPermissions")
            && wt_bypass_sess.permission_mode_origin == Some(PermissionModeOrigin::Agent)
            && main_bypass_err.code == "chat_agent_bypass_outside_worktree"
            && plain_bypass_err.code == "chat_agent_bypass_outside_worktree"
            && sub_bypass_err.code == "chat_agent_bypass_outside_worktree"
            && !proj_bypass_argv.contains("--permission-mode bypassPermissions")
            && pmb_argv.contains("--permission-mode bypassPermissions")
            && person_main_bypass.permission_mode_origin == Some(PermissionModeOrigin::Person),
        json!({
            "wtBypass": wt_bypass_argv.contains("--permission-mode bypassPermissions"),
            "mainRefused": main_bypass_err.code,
            "plainRefused": plain_bypass_err.code,
            "subRefused": sub_bypass_err.code,
            "projIgnored": !proj_bypass_argv.contains("--permission-mode bypassPermissions"),
            "personMainAllowed": pmb_argv.contains("--permission-mode bypassPermissions"),
        }),
    );

    j.step("bypass table resume rows, item 27 (mode override stays), item 29 (unsent first turn survives refusal), and set_harness");
    let (_, _, _, _person_resumed) = c
        .resume_session_stream(
            person_main_bypass.id.clone(),
            None,
            None,
            Some(PermissionMode::BypassPermissions),
            None,
        )
        .await
        .expect("person-picked bypass resumes in main");
    kill_and_wait_ended(&c, &person_main_bypass.id).await;

    let (_, _, _, _switched_default) = c
        .resume_session_stream(
            person_main_bypass.id.clone(),
            None,
            None,
            Some(PermissionMode::Default),
            None,
        )
        .await
        .expect("switch to default on resume");
    kill_and_wait_ended(&c, &person_main_bypass.id).await;
    let (_, _, _, mut resumed_none_ev) = c
        .resume_session_stream(person_main_bypass.id.clone(), None, None, None, None)
        .await
        .expect("resume with None does not restore agent bypass");
    c.send_user_message(
        person_main_bypass.id.clone(),
        "confirm item 27 mode".into(),
        vec![],
        None,
        Some(uuid::Uuid::new_v4().to_string()),
        None,
    )
    .await
    .expect("send item 27 turn");
    wait_turn_done(&mut resumed_none_ev).await;
    let item27_argv = last_claude_argv(&sandbox, &person_main_bypass.id);
    let _ = c.kill_session(person_main_bypass.id).await;

    let preupdate_id = uuid::Uuid::new_v4().to_string();
    let db_path = sandbox.app_data.join("hyprlayer.db");
    {
        let conn = rusqlite::Connection::open(&db_path).expect("open db");
        conn.execute(
            "INSERT INTO sessions (id, workstream_id, stage, harness, cwd, state, started_at, requested_permission_mode, origin)
             VALUES (?1, ?2, 'general', 'claude', ?3, 'idle', 1.0, 'bypassPermissions', 'user')",
            rusqlite::params![preupdate_id, main_ws, repo.to_string_lossy()],
        )
        .expect("insert pre-update row");
    }
    let (_, _, _, _pre_ev) = c
        .resume_session_stream(
            preupdate_id.clone(),
            None,
            None,
            Some(PermissionMode::BypassPermissions),
            None,
        )
        .await
        .expect("pre-update bypass chat in main still resumes");
    let _ = c.kill_session(preupdate_id).await;

    let wt2_view = create_workstream(&mut j, &c, &project, "Worktree Vanishes").await;
    let wt2_ws = text(&wt2_view, "/item/id");
    let wt2_tree = PathBuf::from(text(&wt2_view, "/item/worktreePath"));
    let fail_agent = user_agents.join("fail-then-move.md");
    write_file(
        &fail_agent,
        "---\nname: fail-then-move\ndescription: Item 29\nmodel: opus-4-8\npermissionMode: bypassPermissions\n---\nITEM29_PROMPT\n",
    );
    let fail_key = fail_agent.to_string_lossy().into_owned();
    update_settings(&mut j, &c, {
        let fail_key = fail_key.clone();
        move |s| {
            s.agents.overlays.insert(
                fail_key.clone(),
                AgentOverlay {
                    harness_models: BTreeMap::from([("codex".into(), "gpt-5.4-codex".into())]),
                    ..AgentOverlay::default()
                },
            );
        }
    })
    .await;

    let (wt2_sess, _, _, _) = c
        .start_stage_session_stream(
            wt2_ws.clone(),
            Stage::General,
            "UNSENT_FIRST_TURN_ITEM29".into(),
            vec![],
            StreamStartOpts {
                agent_key: Some(fail_key.clone()),
                ..Default::default()
            },
        )
        .await
        .expect("prepare item 29 session in worktree");
    c.set_binary_override(
        hyprlayer_core::process::binaries::BinaryKind::Claude,
        Some("/nonexistent/claude-missing".into()),
    )
    .await
    .expect("override claude missing");
    let _ = c.launch_and_converse(wt2_sess.id.clone()).await;
    c.set_binary_override(hyprlayer_core::process::binaries::BinaryKind::Claude, None)
        .await
        .expect("restore claude");

    let (swap_sess, _, _, _) = c
        .start_stage_session_stream(
            wt2_ws.clone(),
            Stage::General,
            "harness change test".into(),
            vec![],
            StreamStartOpts {
                agent_key: Some(fail_key),
                permission_mode: Some(PermissionMode::Default),
                ..Default::default()
            },
        )
        .await
        .expect("prepare harness change session");
    c.set_binary_override(
        hyprlayer_core::process::binaries::BinaryKind::Claude,
        Some("/nonexistent/claude-missing".into()),
    )
    .await
    .expect("override claude missing 2");
    let _ = c.launch_and_converse(swap_sess.id.clone()).await;
    c.set_binary_override(hyprlayer_core::process::binaries::BinaryKind::Claude, None)
        .await
        .expect("restore claude 2");
    c.set_session_harness(swap_sess.id.clone(), Harness::Codex, None, None)
        .await
        .expect("set_session_harness keeps agent and switches model");
    let after_swap = c
        .list_sessions(wt2_ws.clone())
        .await
        .expect("list after swap")
        .into_iter()
        .find(|s| s.id == swap_sess.id)
        .expect("swapped row");
    c.set_session_harness(
        swap_sess.id.clone(),
        Harness::Claude,
        Some("default".into()),
        None,
    )
    .await
    .expect("set_session_harness with explicit default clears model");
    let after_swap_default = c
        .list_sessions(wt2_ws.clone())
        .await
        .expect("list after default swap")
        .into_iter()
        .find(|s| s.id == swap_sess.id)
        .expect("default swapped row");

    let wt2_git = wt2_tree.join(".git");
    std::fs::remove_file(&wt2_git).expect("remove worktree .git pointer");
    let moved_resume_err = c
        .resume_session_stream(
            wt2_sess.id.clone(),
            None,
            None,
            Some(PermissionMode::BypassPermissions),
            None,
        )
        .await
        .err()
        .expect("agent bypass resume after worktree lost must refuse");

    let saved_snapshot: String = {
        let conn = rusqlite::Connection::open(&db_path).expect("open db for snapshot corrupt");
        conn.query_row(
            "SELECT agent_snapshot FROM sessions WHERE id = ?1",
            rusqlite::params![wt2_sess.id],
            |r| r.get(0),
        )
        .expect("read saved snapshot")
    };
    let mut corrupt_codes = Vec::new();
    for bad in [None::<&str>, Some("{bad-json"), Some("{}")] {
        {
            let conn = rusqlite::Connection::open(&db_path).expect("open db for corrupt");
            conn.execute(
                "UPDATE sessions SET agent_snapshot = ?2 WHERE id = ?1",
                rusqlite::params![wt2_sess.id, bad],
            )
            .expect("corrupt snapshot");
        }
        let code = c
            .resume_session_stream(
                wt2_sess.id.clone(),
                None,
                None,
                Some(PermissionMode::Default),
                None,
            )
            .await
            .err()
            .map(|e| e.code)
            .unwrap_or_else(|| "unexpected_ok".into());
        corrupt_codes.push(code);
    }
    {
        let conn = rusqlite::Connection::open(&db_path).expect("open db for restore");
        conn.execute(
            "UPDATE sessions SET agent_snapshot = ?2 WHERE id = ?1",
            rusqlite::params![wt2_sess.id, saved_snapshot],
        )
        .expect("restore snapshot");
    }

    let (_, _, _, mut recovered_ev) = c
        .resume_session_stream(
            wt2_sess.id.clone(),
            None,
            None,
            Some(PermissionMode::Default),
            None,
        )
        .await
        .expect("after mode change to Default, resume succeeds and replays first turn");
    wait_turn_done(&mut recovered_ev).await;
    let recovered_stdin = read_claude_log(&sandbox, &wt2_sess.id, "stdin.log");
    let _ = c.kill_session(wt2_sess.id).await;

    let corrupt_all_malformed = corrupt_codes
        .iter()
        .all(|code| code == "chat_agent_malformed");
    j.guard(
        "item 27 keeps person mode, item 29 refuses lost-worktree agent bypass and corrupt snapshots while preserving unsent first turn, set_harness switches to Codex model",
        !item27_argv.contains("--permission-mode bypassPermissions")
            && moved_resume_err.code == "chat_agent_bypass_outside_worktree"
            && corrupt_all_malformed
            && recovered_stdin.contains("UNSENT_FIRST_TURN_ITEM29")
            && after_swap.harness == Harness::Codex
            && after_swap.model.as_deref() == Some("gpt-5.4-codex")
            && after_swap.agent_name.as_deref() == Some("fail-then-move")
            && after_swap_default.harness == Harness::Claude
            && after_swap_default.model.is_none(),
        json!({
            "item27NoBypassReturn": !item27_argv.contains("--permission-mode bypassPermissions"),
            "movedWorktreeRefused": moved_resume_err.code,
            "corruptSnapshotCodes": corrupt_codes,
            "item29Replayed": recovered_stdin.contains("UNSENT_FIRST_TURN_ITEM29"),
            "swapHarness": after_swap.harness.as_str(),
            "swapModel": after_swap.model,
            "swapDefaultModelNone": after_swap_default.model.is_none(),
            "swapAgent": after_swap.agent_name,
        }),
    );

    let _ = server.shutdown(&c).await;
    j.finish();
}

async fn start_and_launch(
    c: &RpcClient,
    ws: &str,
    stage: Stage,
    input: &str,
    opts: StreamStartOpts,
) -> (Session, String, u64, EventStream<SessionEvent>) {
    let (session, prompt, sid, events) = c
        .start_stage_session_stream(ws.to_string(), stage, input.to_string(), vec![], opts)
        .await
        .expect("start_stage_session_stream");
    c.launch_and_converse(session.id.clone())
        .await
        .expect("launch_and_converse");
    (session, prompt, sid, events)
}

async fn wait_turn_done(events: &mut EventStream<SessionEvent>) {
    let ok = tokio::time::timeout(IO, async {
        while let Some(ev) = events.recv().await {
            if matches!(ev, SessionEvent::TurnDone { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(ok, "turn finished within timeout");
}

async fn kill_and_wait_ended(c: &RpcClient, session_id: &str) {
    let _ = c.kill_session(session_id.to_string()).await;
    let ended = tokio::time::timeout(IO, async {
        loop {
            let active = c
                .list_active_sessions()
                .await
                .expect("list_active_sessions");
            if !active.iter().any(|a| a.session.id == session_id) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(ended.is_ok(), "session {session_id} ended within timeout");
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

fn last_claude_argv(sandbox: &Sandbox, session_id: &str) -> String {
    let path = sandbox
        .root
        .join("goal-control")
        .join(session_id)
        .join("argv.log");
    std::fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .last()
        .unwrap_or_default()
        .to_string()
}

fn read_claude_log(sandbox: &Sandbox, session_id: &str, name: &str) -> String {
    let path = sandbox
        .root
        .join("goal-control")
        .join(session_id)
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_default()
}

fn codex_requests(sandbox: &Sandbox, session_id: &str) -> Vec<Value> {
    let path = sandbox
        .root
        .join("agent-control")
        .join(session_id)
        .join("requests.log");
    std::fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn codex_launch_argvs(sandbox: &Sandbox, session_id: &str) -> String {
    let path = sandbox
        .root
        .join("agent-control")
        .join(session_id)
        .join("launches.jsonl");
    std::fs::read_to_string(&path).unwrap_or_default()
}

fn find_codex_method<'a>(reqs: &'a [Value], method: &str) -> Option<&'a Value> {
    reqs.iter().find(|r| r["method"] == method)
}

async fn provider_session_id(c: &RpcClient, ws: &str, session_id: &str) -> String {
    provider_session_id_other(c, ws, session_id, "").await
}

async fn provider_session_id_other(
    c: &RpcClient,
    ws: &str,
    session_id: &str,
    exclude: &str,
) -> String {
    let found = tokio::time::timeout(IO, async {
        loop {
            if let Ok(list) = c.list_sessions(ws.to_string()).await
                && let Some(pid) = list
                    .into_iter()
                    .find(|s| s.id == session_id)
                    .and_then(|s| s.provider_session_id)
                    .filter(|pid| pid != exclude)
            {
                return pid;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await;
    found.expect("provider_session_id recorded")
}

fn read_opencode_session(sandbox: &Sandbox, opencode_id: &str) -> Value {
    let path = sandbox
        .app_data
        .join("opencode")
        .join("opencode-stub")
        .join("sessions")
        .join(format!("{opencode_id}.json"));
    let raw = std::fs::read_to_string(&path).unwrap_or_default();
    serde_json::from_str(&raw).unwrap_or(Value::Null)
}

fn extract_helper_guard_policy_path(settings_log: &str) -> Option<PathBuf> {
    let val: Value = serde_json::from_str(settings_log.lines().next()?).ok()?;
    let entries = val.pointer("/hooks/PreToolUse")?.as_array()?;
    for entry in entries {
        for hook in entry.get("hooks")?.as_array()? {
            let cmd = hook.get("command")?.as_str()?;
            if let Some((_, rest)) = cmd.split_once("helper-guard ") {
                let trimmed = rest.trim().trim_matches('\'').trim_matches('"');
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    None
}

fn run_claude_helper_guard(
    policy_path: &Path,
    tool_name: &str,
    tool_input: Value,
    live_mode: &str,
) -> Option<String> {
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "permission_mode": live_mode,
        "tool_name": tool_name,
        "tool_input": tool_input,
    });
    let mut child = std::process::Command::new(hyprlayer_e2e::server_binary())
        .args(["helper-guard", &policy_path.to_string_lossy()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(payload.to_string().as_bytes());
    }
    let out = child.wait_with_output().ok()?;
    if out.stdout.is_empty() {
        return Some("allow".to_string());
    }
    let body: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    body.pointer("/hookSpecificOutput/permissionDecision")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn find_agy_policy_path(launch: &Value) -> Option<PathBuf> {
    let add_dirs = launch.get("addDirs")?.as_array()?;
    for dir in add_dirs {
        let path = PathBuf::from(dir.as_str()?)
            .join(".agents")
            .join("policy.json");
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn run_agy_stage_guard(policy_path: &Path, tool_name: &str, args: Value) -> Option<String> {
    let payload = json!({
        "toolCall": {
            "name": tool_name,
            "args": args,
        },
        "cwd": ".",
    });
    let mut child = std::process::Command::new(hyprlayer_e2e::server_binary())
        .args(["stage-guard", &policy_path.to_string_lossy()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(payload.to_string().as_bytes());
    }
    let out = child.wait_with_output().ok()?;
    let body: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    body.get("decision")
        .and_then(Value::as_str)
        .map(str::to_string)
}

async fn probe_old_server_refusal(ws: &str) -> hyprlayer_proto::WireError {
    let (client_io, server_io) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        let (rd, mut wr) = tokio::io::split(server_io);
        let mut lines = BufReader::new(rd).lines();
        let _ = lines.next_line().await;
        let hello: ControlFrame<Value, Value, Value, Value, Value> = ControlFrame::Hello {
            protocol_version: hyprlayer_proto::PROTOCOL_VERSION,
            build: Some("old".into()),
            version: Some("0.10.3".into()),
            features: vec![],
            stream_window: None,
            os: None,
        };
        let line = serde_json::to_string(&hello).expect("encode hello");
        let bytes = hyprlayer_proto::frame::encode_control(&line);
        let _ = wr.write_all(&bytes).await;
        let _ = wr.flush().await;
        let _ = lines.next_line().await;
    });
    let client = RpcClient::connect(client_io)
        .await
        .expect("connect old peer");
    client
        .start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            "hello".into(),
            vec![],
            StreamStartOpts {
                agent_key: Some("some-agent".into()),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("old server must refuse chat_agent")
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dir");
    }
    std::fs::write(path, content).expect("write file");
}
