use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hyprlayer_core::agents::{AgentOverlay, AgentRule, AgentRuleAction};
use hyprlayer_core::models::goal::{GoalCheck, GoalLimits, GoalSource, GoalSpec, GoalStatus};
use hyprlayer_core::models::{AgentControlLevel, PermissionMode};
use hyprlayer_core::runtime::goals::{GoalTarget, StartGoalRequest};
use hyprlayer_core::{Harness, Session, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{set_level, update_settings};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{
    Journey, Request, Sandbox, Server, Value, agy_stub, codex_lead_stub, eventually, goal_stub,
    json, launch_capture, server_binary, text,
};
use hyprlayer_server::client::{EventStream, RpcClient};
use hyprlayer_server::streams::{StreamRequest, StreamResponse, StreamStartOpts};

use super::diff::{diff_against, diff_launches};

pub const IO: Duration = Duration::from_secs(30);

pub const MODES: [PermissionMode; 6] = [
    PermissionMode::Default,
    PermissionMode::AcceptEdits,
    PermissionMode::Plan,
    PermissionMode::Auto,
    PermissionMode::DontAsk,
    PermissionMode::BypassPermissions,
];

pub const STAGES: [Stage; 8] = [
    Stage::General,
    Stage::Research,
    Stage::Plan,
    Stage::Implement,
    Stage::Validate,
    Stage::Commit,
    Stage::Ship,
    Stage::Revise,
];

pub struct AgentFixtures {
    pub tools_key: String,
    pub rules_key: String,
    pub codex_rules_key: String,
    pub offline_key: String,
    pub confined_key: String,
    pub locked_key: String,
}

pub struct RecordEnv {
    pub sandbox: Sandbox,
    pub _server: Server,
    pub client: Arc<RpcClient>,
    pub project: String,
    pub workstream: String,
    pub worktree: String,
    pub branch: String,
    pub ctl: PathBuf,
}

impl RecordEnv {
    pub async fn start(scenario: &'static str) -> (Self, Journey) {
        let mut sandbox = Sandbox::new();
        sandbox.set_env("USERPROFILE", sandbox.home.clone());
        sandbox.set_env("XDG_CONFIG_HOME", sandbox.home.join(".config"));
        sandbox.set_env("GIT_CONFIG_GLOBAL", sandbox.home.join(".gitconfig"));
        sandbox.set_env("HYPRLAYER_CLAUDE_RESUME_WAIT_MS", "5000");

        let codex_home = sandbox.home.join(".codex");
        std::fs::create_dir_all(codex_home.join("rules")).expect("create codex home");
        std::fs::write(codex_home.join("auth.json"), "{}").expect("write auth.json");
        std::fs::write(codex_home.join("rules/default.rules"), "").expect("write rules");

        goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
        goal_stub::control(&sandbox, "idle-turn", "");
        codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
        sandbox.stage_binary("opencode", Path::new(env!("CARGO_BIN_EXE_opencode_stub")));
        agy_stub::stage(&sandbox, env!("CARGO_BIN_EXE_agy_stub"));

        launch_capture::enable(&sandbox);
        launch_capture::set_flag(&sandbox, "claude-transcripts", "1");

        let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
        let mut j = Journey::new(scenario, &sandbox);
        let ctl_raw = server_binary();
        let ctl = dunce::canonicalize(&ctl_raw).unwrap_or_else(|_| ctl_raw.to_path_buf());
        alias_ctl(&mut j, &ctl_raw, &ctl);

        let server = Server::start(&sandbox).await;
        let client = server.client();
        let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
        set_level(&mut j, &client, AgentControlLevel::Full).await;
        update_settings(&mut j, &client, |s| {
            s.tab_titles.enabled = false;
            s.recaps.enabled = false;
        })
        .await;

        let view = create_workstream(&mut j, &client, &project, "Record").await;
        let workstream = text(&view, "/item/id");
        let worktree = text(&view, "/item/worktreePath");
        let branch = text(&view, "/item/branch");

        j.alias(&workstream, "$WORKSTREAM");
        j.alias(&worktree, "$WORKTREE");
        if cfg!(windows) {
            j.alias(worktree.replace('\\', "/"), "$WORKTREE");
        }
        j.alias(&branch, "$BRANCH");
        j.alias(
            hyprlayer_server::socket::profile_hash(&sandbox.app_data),
            "$PROFILE_HASH",
        );

        let env = Self {
            sandbox,
            _server: server,
            client,
            project,
            workstream,
            worktree,
            branch,
            ctl,
        };
        (env, j)
    }

    pub async fn install_agents(&self, j: &mut Journey) -> AgentFixtures {
        let dir = self.sandbox.home.join(".claude").join("agents");
        std::fs::create_dir_all(&dir).expect("create agents dir");
        let fixtures = write_agent_files(&dir);
        apply_agent_overlays(j, &self.client, &fixtures).await;
        fixtures
    }

    pub fn scrub(&self, value: Value) -> Value {
        let mut scrubber = Scrubber::new(self);
        scrubber.scrub(value)
    }
}

fn write_agent_files(dir: &Path) -> AgentFixtures {
    let write = |name: &str, body: &str| {
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write agent fixture");
        path.to_string_lossy().into_owned()
    };
    AgentFixtures {
        tools_key: write(
            "rec-tools.md",
            "---\nname: rec-tools\ndescription: Tool list agent\ntools: Read, Bash\n---\nTool list prompt.\n",
        ),
        rules_key: write(
            "rec-rules.md",
            "---\nname: rec-rules\ndescription: Rules agent\n---\nRules prompt.\n",
        ),
        codex_rules_key: write(
            "rec-codex-rules.md",
            "---\nname: rec-codex-rules\ndescription: Codex deny rules agent\n---\nCodex rules prompt.\n",
        ),
        offline_key: write(
            "rec-offline.md",
            "---\nname: rec-offline\ndescription: Offline agent\nmcpServers:\n  ext:\n    command: echo\n    args: [hi]\n---\nOffline prompt.\n",
        ),
        confined_key: write(
            "rec-confined.md",
            "---\nname: rec-confined\ndescription: Confined agent\n---\nConfined prompt.\n",
        ),
        locked_key: write(
            "rec-locked.md",
            "---\nname: rec-locked\ndescription: Offline confined agent with rules\n---\nLocked prompt.\n",
        ),
    }
}

async fn apply_agent_overlays(j: &mut Journey, client: &RpcClient, fixtures: &AgentFixtures) {
    let rules = vec![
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
    let codex_rules = vec![AgentRule {
        id: "r-deny".into(),
        action: AgentRuleAction::Deny,
        pattern: "Bash(git push:*)".into(),
    }];
    let (rk, crk, ok, ck, lk) = (
        fixtures.rules_key.clone(),
        fixtures.codex_rules_key.clone(),
        fixtures.offline_key.clone(),
        fixtures.confined_key.clone(),
        fixtures.locked_key.clone(),
    );
    update_settings(j, client, move |s| {
        s.agents.overlays.insert(
            rk.clone(),
            AgentOverlay {
                rules: rules.clone(),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            crk.clone(),
            AgentOverlay {
                rules: codex_rules.clone(),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            ok.clone(),
            AgentOverlay {
                network: Some(false),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            ck.clone(),
            AgentOverlay {
                outside_worktree: Some(false),
                ..AgentOverlay::default()
            },
        );
        s.agents.overlays.insert(
            lk.clone(),
            AgentOverlay {
                network: Some(false),
                outside_worktree: Some(false),
                rules: codex_rules.clone(),
                ..AgentOverlay::default()
            },
        );
    })
    .await;
}

pub async fn wait_lead_turns(env: &RecordEnv, session_id: &str, want: usize) {
    let client = env.client.clone();
    let sid = session_id.to_string();
    let done = eventually(IO, || {
        let client = client.clone();
        let sid = sid.clone();
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                client.get_session_log(sid).await.ok().is_some_and(|log| {
                    log.iter()
                        .filter(|e| matches!(e.event, SessionEvent::TurnDone { .. }))
                        .count()
                        >= want
                })
            })
        })
    })
    .await;
    assert!(done, "lead session completed {want} turn(s)");
}

pub async fn kill_and_wait_inactive(env: &RecordEnv, session_id: &str) {
    env.client
        .force_stop_session(session_id.to_string())
        .await
        .expect("stop lead session");
    let client = env.client.clone();
    let sid = session_id.to_string();
    let inactive = eventually(IO, || {
        let client = client.clone();
        let sid = sid.clone();
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                client
                    .list_active_sessions()
                    .await
                    .ok()
                    .is_some_and(|list| list.iter().all(|a| a.session.id != sid))
            })
        })
    })
    .await;
    assert!(inactive, "lead session became inactive after stop");
}

pub fn alias_ctl(j: &mut Journey, raw: &Path, canon: &Path) {
    for path in [raw, canon] {
        let s = path.display().to_string();
        j.alias(&s, "$CTL");
        if cfg!(windows) {
            j.alias(s.replace('\\', "/"), "$CTL");
        }
    }
}

pub async fn start_and_complete(
    client: &RpcClient,
    workstream: &str,
    stage: Stage,
    prompt: &str,
    opts: StreamStartOpts,
) -> Result<Session, hyprlayer_proto::WireError> {
    let (session, _, _, mut events) = client
        .start_stage_session_stream(workstream.into(), stage, prompt.into(), vec![], opts)
        .await?;
    client
        .call(Request::LaunchAndConverse {
            session_id: session.id.clone(),
        })
        .await?;
    wait_turn_done(&mut events).await;
    Ok(session)
}

pub async fn resume_and_complete(
    client: &RpcClient,
    session_id: &str,
    prompt: &str,
) -> Result<(), hyprlayer_proto::WireError> {
    resume_with_mode_and_complete(client, session_id, None, prompt).await
}

pub async fn resume_with_mode_and_complete(
    client: &RpcClient,
    session_id: &str,
    mode: Option<PermissionMode>,
    prompt: &str,
) -> Result<(), hyprlayer_proto::WireError> {
    let (_, _, _, mut events) = client
        .resume_session_stream(session_id.into(), None, None, mode, None)
        .await?;
    client
        .send_user_message(
            session_id.into(),
            prompt.into(),
            vec![],
            None,
            Some(uuid::Uuid::new_v4().to_string()),
            None,
        )
        .await?;
    wait_turn_done(&mut events).await;
    Ok(())
}

pub fn compact_launches_in(base: &Value, mut rec: Value) -> Value {
    if let Some(arr) = rec.get("launches").and_then(Value::as_array).cloned() {
        rec["launches"] = diff_launches(base, &arr);
    }
    rec
}

pub fn compact_http_in(base: &Value, mut rec: Value) -> Value {
    if let Some(http) = rec.get("http").cloned() {
        rec["http"] = diff_against(base, &http);
    }
    rec
}

async fn wait_launch_message<F>(sandbox: &Sandbox, provider: &str, label: &str, predicate: F)
where
    F: Fn(&Value) -> bool,
{
    let ok = eventually(IO, || {
        launch_capture::read_launches(sandbox, provider)
            .iter()
            .any(|l| {
                l.get("messages")
                    .and_then(Value::as_array)
                    .is_some_and(|msgs| msgs.iter().any(&predicate))
            })
    })
    .await;
    assert!(ok, "captured {label} message for {provider}");
}

async fn try_in_place_mode_switch(
    env: &RecordEnv,
    harness: Harness,
    session_id: &str,
    base: &Value,
) -> Value {
    let provider = harness.as_str();
    if harness == Harness::Opencode {
        launch_capture::clear_http(&env.sandbox);
    }
    match env
        .client
        .set_session_permission_mode(session_id.to_string(), Some(PermissionMode::AcceptEdits))
        .await
    {
        Ok(()) => match harness {
            Harness::Opencode => env.scrub(json!({
                "http": launch_capture::read_http(&env.sandbox),
            })),
            Harness::Claude => {
                wait_launch_message(&env.sandbox, provider, "set_permission_mode", |m| {
                    m.pointer("/request/subtype") == Some(&json!("set_permission_mode"))
                        && m.pointer("/request/mode") == Some(&json!("acceptEdits"))
                })
                .await;
                compact_launches_in(
                    base,
                    env.scrub(json!({
                        "launches": launch_capture::read_launches(&env.sandbox, provider),
                    })),
                )
            }
            Harness::Antigravity => {
                wait_launch_message(&env.sandbox, provider, "session/set_mode", |m| {
                    m.get("method") == Some(&json!("session/set_mode"))
                        && m.pointer("/params/modeId") == Some(&json!("accept-edits"))
                })
                .await;
                compact_launches_in(
                    base,
                    env.scrub(json!({
                        "launches": launch_capture::read_launches(&env.sandbox, provider),
                    })),
                )
            }
            Harness::Codex => compact_launches_in(
                base,
                env.scrub(json!({
                    "launches": launch_capture::read_launches(&env.sandbox, provider),
                })),
            ),
        },
        Err(e) => env.scrub(json!({ "refused": { "code": e.code, "message": e.message } })),
    }
}

pub async fn record_mode_switch(
    env: &RecordEnv,
    harness: Harness,
    model: Option<&str>,
    agent_key: Option<&str>,
    base: &Value,
) -> Value {
    let provider = harness.as_str();
    launch_capture::clear_records(&env.sandbox, provider);
    if harness == Harness::Opencode {
        launch_capture::clear_http(&env.sandbox);
    }
    let sess = start_and_complete(
        &env.client,
        &env.workstream,
        Stage::General,
        "before mode switch",
        StreamStartOpts {
            harness: Some(harness),
            model: model.map(str::to_string),
            agent_key: agent_key.map(str::to_string),
            permission_mode: Some(PermissionMode::Default),
            ..Default::default()
        },
    )
    .await
    .expect("start session for mode switch");

    let mut out = serde_json::Map::new();
    out.insert(
        "inPlaceAcceptEdits".into(),
        try_in_place_mode_switch(env, harness, &sess.id, base).await,
    );
    if harness == Harness::Antigravity {
        let bypass_err = env
            .client
            .set_session_permission_mode(sess.id.clone(), Some(PermissionMode::BypassPermissions))
            .await
            .expect_err("antigravity bypass switch requires restart");
        out.insert(
            "inPlaceBypass".into(),
            env.scrub(
                json!({ "refused": { "code": bypass_err.code, "message": bypass_err.message } }),
            ),
        );
    }

    kill_and_wait_inactive(env, &sess.id).await;
    launch_capture::clear_records(&env.sandbox, provider);
    if harness == Harness::Opencode {
        launch_capture::clear_http(&env.sandbox);
    }
    resume_with_mode_and_complete(
        &env.client,
        &sess.id,
        Some(PermissionMode::BypassPermissions),
        "after mode relaunch",
    )
    .await
    .expect("relaunch in bypass mode");
    let relaunch = match harness {
        Harness::Opencode => compact_http_in(
            base,
            env.scrub(json!({ "http": launch_capture::read_http(&env.sandbox) })),
        ),
        Harness::Claude | Harness::Codex | Harness::Antigravity => compact_launches_in(
            base,
            env.scrub(json!({
                "launches": launch_capture::read_launches(&env.sandbox, provider),
            })),
        ),
    };
    kill_and_wait_inactive(env, &sess.id).await;
    out.insert("relaunchBypass".into(), relaunch);
    Value::Object(out)
}

pub async fn wait_turn_done(events: &mut EventStream<SessionEvent>) {
    let _ = tokio::time::timeout(IO, async {
        while let Some(ev) = events.recv().await {
            if matches!(
                ev,
                SessionEvent::TurnDone { .. } | SessionEvent::Exited { .. }
            ) {
                break;
            }
        }
    })
    .await;
}

pub async fn rewind_session(client: &RpcClient, session_id: &str, user_turn: u32) -> Value {
    let req = StreamRequest::RewindSession {
        session_id: session_id.into(),
        user_turn,
        permission_mode: None,
        echo_user_messages: true,
        with_meta: false,
        all_partials: false,
    };
    match client.open_session_stream(req).await {
        Ok((
            StreamResponse::RewindSession {
                agent_rewound,
                live_rewound,
                ..
            },
            _,
            _,
        )) => json!({ "agent": agent_rewound, "live": live_rewound }),
        Ok((other, _, _)) => panic!("unexpected rewind response: {other:?}"),
        Err(e) => json!({ "refused": e.code, "message": e.message }),
    }
}

pub fn clear_provider_session_id(sandbox: &Sandbox, session_id: &str) {
    let db =
        rusqlite::Connection::open(sandbox.app_data.join("hyprlayer.db")).expect("open sandbox db");
    db.execute(
        "UPDATE sessions SET claude_session_id = NULL WHERE id = ?1",
        [session_id],
    )
    .expect("clear claude_session_id");
}

pub fn db_session_state(sandbox: &Sandbox, session_id: &str) -> Value {
    let db =
        rusqlite::Connection::open(sandbox.app_data.join("hyprlayer.db")).expect("open sandbox db");
    let row: Option<(String, Option<String>)> = db
        .query_row(
            "SELECT state, claude_session_id FROM sessions WHERE id = ?1",
            [session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    let orphans: Vec<i64> = db
        .prepare("SELECT pid FROM orphan_pids WHERE session_id = ?1 ORDER BY pid")
        .ok()
        .map(|mut stmt| {
            stmt.query_map([session_id], |r| r.get(0))
                .ok()
                .map(|rows| rows.flatten().collect())
                .unwrap_or_default()
        })
        .unwrap_or_default();
    match row {
        Some((state, pid)) => json!({
            "state": state,
            "hasProviderId": pid.is_some(),
            "orphanPidCount": orphans.len(),
        }),
        None => json!({ "missing": true, "orphanPidCount": orphans.len() }),
    }
}

pub fn leftover_dirs(sandbox: &Sandbox, session_id: &str) -> Value {
    let launch_dir = sandbox.app_data.join("agent-control").join("launch");
    let launch_count = std::fs::read_dir(&launch_dir)
        .into_iter()
        .flatten()
        .flatten()
        .count();
    let lead_scratch = sandbox
        .app_data
        .join("lead-scratch")
        .join(session_id)
        .exists();
    let claude_projects = sandbox.home.join(".claude").join("projects");
    let mut transcripts = Vec::new();
    if let Ok(dirs) = std::fs::read_dir(&claude_projects) {
        for dir in dirs.flatten() {
            if let Ok(files) = std::fs::read_dir(dir.path()) {
                for file in files.flatten() {
                    let name = file.file_name().to_string_lossy().into_owned();
                    let label = if name == format!("{session_id}.jsonl") {
                        "active.jsonl".to_string()
                    } else if let Some(rest) = name.strip_prefix(&format!("{session_id}.")) {
                        let kind = rest.rsplit('.').next().unwrap_or(rest);
                        format!("aside.{kind}")
                    } else {
                        continue;
                    };
                    transcripts.push(label);
                }
            }
        }
    }
    transcripts.sort();
    json!({
        "launchDirCount": launch_count,
        "leadScratchExists": lead_scratch,
        "transcripts": transcripts,
    })
}

fn goal_spec_for(harness: Harness, plan_rel: &str) -> GoalSpec {
    let limits = match harness {
        Harness::Claude | Harness::Opencode => GoalLimits {
            max_iterations: 1,
            max_cost_usd: Some(2.5),
            max_tokens: None,
            max_active_secs: 300,
        },
        Harness::Codex | Harness::Antigravity => GoalLimits {
            max_iterations: 1,
            max_cost_usd: None,
            max_tokens: Some(100_000),
            max_active_secs: 300,
        },
    };
    GoalSpec {
        condition: "Complete the recorded goal".into(),
        work_prompt: "Complete the recorded goal".into(),
        source: GoalSource::Plan,
        source_ref: Some(plan_rel.into()),
        source_phase: None,
        checks: vec![
            GoalCheck::Command {
                command: "echo ok".into(),
                timeout_secs: 30,
                label: Some("check".into()),
                cwd: None,
                phases: vec![],
            },
            GoalCheck::Validation {
                plan_path: plan_rel.into(),
            },
        ],
        limits,
    }
}

pub async fn run_goal_with_budget_and_validate(
    env: &RecordEnv,
    harness: Harness,
    model: Option<&str>,
) -> Value {
    let plan_rel = "plans/record-plan.md";
    let plan_path = Path::new(&env.worktree).join(plan_rel);
    std::fs::create_dir_all(plan_path.parent().expect("plan parent")).expect("create plan dir");
    std::fs::write(
        &plan_path,
        "# Record Plan\n\n## Phase 1\n- [ ] Check it\n\n### Automated Verification\n- `cargo check`\n",
    )
    .expect("write plan");

    let provider = harness.as_str();
    launch_capture::clear_records(&env.sandbox, provider);
    if harness == Harness::Opencode {
        launch_capture::clear_http(&env.sandbox);
    }

    let started = env
        .client
        .start_goal(StartGoalRequest {
            target: GoalTarget::NewSession {
                workstream_id: env.workstream.clone(),
                stage: Stage::Implement,
                harness: Some(harness),
                model: model.map(str::to_string),
                effort: None,
                permission_mode: Some(PermissionMode::BypassPermissions),
                attached_docs: vec![],
            },
            spec: goal_spec_for(harness, plan_rel),
        })
        .await;

    let goal = match started {
        Ok(goal) => goal,
        Err(e) => return json!({ "refused": { "code": e.code, "message": e.message } }),
    };

    let goal_id = goal.id.clone();
    let client = env.client.clone();
    let done = eventually(IO, || {
        let client = client.clone();
        let goal_id = goal_id.clone();
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                client
                    .get_goal(goal_id)
                    .await
                    .ok()
                    .is_some_and(|detail| !matches!(detail.goal.status, GoalStatus::Running))
            })
        })
    })
    .await;

    if harness == Harness::Claude {
        let _ = eventually(IO, || {
            launch_capture::read_launches(&env.sandbox, provider).len() >= 3
        })
        .await;
    }

    let records = match harness {
        Harness::Opencode => json!({
            "done": done,
            "http": launch_capture::read_http(&env.sandbox),
        }),
        Harness::Claude | Harness::Codex | Harness::Antigravity => json!({
            "done": done,
            "launches": launch_capture::read_launches(&env.sandbox, provider),
        }),
    };
    env.scrub(records)
}

pub struct Scrubber {
    fixed: Vec<(String, String)>,
    uuids: BTreeMap<String, String>,
    msgs: BTreeMap<String, String>,
    oc_sessions: BTreeMap<String, String>,
}

impl Scrubber {
    pub fn new(env: &RecordEnv) -> Self {
        let mut fixed = Vec::new();
        let add = |fixed: &mut Vec<(String, String)>, lit: String, rep: &str| {
            if !lit.is_empty() {
                fixed.push((lit, rep.to_string()));
            }
        };
        let add_path = |fixed: &mut Vec<(String, String)>, raw: String, rep: &str| {
            if raw.is_empty() {
                return;
            }
            if cfg!(windows) {
                fixed.push((raw.replace('\\', "\\\\"), rep.to_string()));
                fixed.push((raw.replace('\\', "/"), rep.to_string()));
            }
            fixed.push((raw, rep.to_string()));
        };
        add_path(&mut fixed, env.worktree.clone(), "$WORKTREE");
        add(&mut fixed, env.workstream.clone(), "$WORKSTREAM");
        add(&mut fixed, env.branch.clone(), "$BRANCH");
        add_path(&mut fixed, env.ctl.display().to_string(), "$CTL");
        add_path(&mut fixed, server_binary().display().to_string(), "$CTL");
        add_path(
            &mut fixed,
            env.sandbox.socket().display().to_string(),
            "$SOCKET",
        );
        add_path(
            &mut fixed,
            env.sandbox.cli_config().display().to_string(),
            "$CLI_CONFIG",
        );
        add_path(
            &mut fixed,
            env.sandbox.root.display().to_string(),
            "$SANDBOX",
        );
        add_path(
            &mut fixed,
            env.sandbox.given.display().to_string(),
            "$SANDBOX",
        );
        add(
            &mut fixed,
            hyprlayer_server::socket::profile_hash(&env.sandbox.app_data),
            "$PROFILE_HASH",
        );
        add(
            &mut fixed,
            format!("plugins/{}", env!("CARGO_PKG_VERSION")),
            "plugins/$VERSION",
        );
        add(
            &mut fixed,
            format!("plugins\\{}", env!("CARGO_PKG_VERSION")),
            "plugins/$VERSION",
        );
        fixed.sort_by_key(|(lit, _)| std::cmp::Reverse(lit.len()));
        Self {
            fixed,
            uuids: BTreeMap::new(),
            msgs: BTreeMap::new(),
            oc_sessions: BTreeMap::new(),
        }
    }

    pub fn scrub(&mut self, value: Value) -> Value {
        self.scrub_with_key(None, value)
    }

    fn scrub_with_key(&mut self, parent_key: Option<&str>, value: Value) -> Value {
        match value {
            Value::String(s) => {
                if parent_key == Some("version") && is_semver(&s) {
                    return Value::String("$VERSION".into());
                }
                Value::String(self.scrub_str(&s))
            }
            Value::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                let mut prev_port = false;
                for item in items {
                    if prev_port
                        && let Value::String(ref s) = item
                        && s.chars().all(|c| c.is_ascii_digit())
                        && !s.is_empty()
                    {
                        out.push(Value::String("$PORT".into()));
                        prev_port = false;
                        continue;
                    }
                    prev_port = matches!(&item, Value::String(s) if s == "--port");
                    out.push(self.scrub_with_key(None, item));
                }
                Value::Array(out)
            }
            Value::Object(map) => {
                let mut entries: Vec<(String, Value)> = map.into_iter().collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                let mut out = serde_json::Map::new();
                for (k, v) in entries {
                    let nk = self.scrub_str(&k);
                    let nv = self.scrub_with_key(Some(nk.as_str()), v);
                    out.insert(nk, nv);
                }
                Value::Object(out)
            }
            other => other,
        }
    }

    fn scrub_str(&mut self, input: &str) -> String {
        let mut text = self
            .fixed
            .iter()
            .fold(input.to_string(), |acc, (lit, rep)| acc.replace(lit, rep));
        text = scrub_ports(&text);
        text = scrub_plugin_version(&text);
        text = scrub_aside_ts(&text);
        text = self.scrub_uuids(&text);
        text = self.scrub_opencode_msg_ids(&text);
        text = self.scrub_opencode_session_ids(&text);
        text
    }

    fn scrub_uuids(&mut self, text: &str) -> String {
        let bytes = text.as_bytes();
        let mut out = String::with_capacity(text.len());
        let mut i = 0;
        while i < bytes.len() {
            if i + 36 <= bytes.len() && is_uuid(&bytes[i..i + 36]) {
                let raw = &text[i..i + 36];
                let next = self.uuids.len() + 1;
                let rep = self
                    .uuids
                    .entry(raw.to_string())
                    .or_insert_with(|| format!("$UUID_{next}"))
                    .clone();
                out.push_str(&rep);
                i += 36;
            } else {
                let ch = text[i..].chars().next().expect("char");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        out
    }

    fn scrub_opencode_msg_ids(&mut self, text: &str) -> String {
        let bytes = text.as_bytes();
        let mut out = String::with_capacity(text.len());
        let mut i = 0;
        while i < bytes.len() {
            if i + 30 <= bytes.len()
                && &bytes[i..i + 4] == b"msg_"
                && bytes[i + 4..i + 30].iter().all(|b| b.is_ascii_hexdigit())
            {
                let raw = &text[i..i + 30];
                let next = self.msgs.len() + 1;
                let rep = self
                    .msgs
                    .entry(raw.to_string())
                    .or_insert_with(|| format!("$MSG_{next}"))
                    .clone();
                out.push_str(&rep);
                i += 30;
            } else {
                let ch = text[i..].chars().next().expect("char");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        out
    }

    fn scrub_opencode_session_ids(&mut self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find("ses_stub") {
            out.push_str(&rest[..at]);
            let tail = &rest[at + "ses_stub".len()..];
            let digits = tail.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits > 0 {
                let raw = &rest[at..at + "ses_stub".len() + digits];
                let next = self.oc_sessions.len() + 1;
                let rep = self
                    .oc_sessions
                    .entry(raw.to_string())
                    .or_insert_with(|| format!("$OC_SES_{next}"))
                    .clone();
                out.push_str(&rep);
                rest = &tail[digits..];
            } else {
                out.push_str("ses_stub");
                rest = tail;
            }
        }
        out.push_str(rest);
        out
    }
}

fn is_uuid(slice: &[u8]) -> bool {
    slice.len() == 36
        && slice[8] == b'-'
        && slice[13] == b'-'
        && slice[18] == b'-'
        && slice[23] == b'-'
        && slice
            .iter()
            .enumerate()
            .all(|(i, b)| matches!(i, 8 | 13 | 18 | 23) || b.is_ascii_hexdigit())
}

fn scrub_ports(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("127.0.0.1:") {
        out.push_str(&rest[..at + "127.0.0.1:".len()]);
        let tail = &rest[at + "127.0.0.1:".len()..];
        let digits = tail.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 {
            out.push_str("$PORT");
            rest = &tail[digits..];
        } else {
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

fn scrub_aside_ts(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(".aside-") {
        out.push_str(&rest[..at + ".aside-".len()]);
        let tail = &rest[at + ".aside-".len()..];
        let digits = tail.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 {
            out.push_str("$TIME");
            rest = &tail[digits..];
        } else {
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

fn is_semver(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

fn scrub_plugin_version(text: &str) -> String {
    let mut out = text.to_string();
    for prefix in ["agent-control/plugin/", "agent-control\\plugin\\"] {
        let mut rebuilt = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(at) = rest.find(prefix) {
            rebuilt.push_str(&rest[..at + prefix.len()]);
            let tail = &rest[at + prefix.len()..];
            let end = tail
                .find(['/', '\\', '"', '\'', ' ', ',', '}', ']'])
                .unwrap_or(tail.len());
            let segment = &tail[..end];
            if is_semver(segment) {
                rebuilt.push_str("$VERSION");
                rest = &tail[end..];
            } else {
                rebuilt.push_str(segment);
                rest = &tail[end..];
            }
        }
        rebuilt.push_str(rest);
        out = rebuilt;
    }
    out
}
