use std::path::Path;
use std::time::Duration;

use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem};
use hyprlayer_core::agents::{AgentOverlay, AgentStatus, overlay_key};
use hyprlayer_core::claude::ClaudeModel;
use hyprlayer_core::models::session::ClientRef;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::{Harness, Stage, WorktreeMode};
use hyprlayer_desktop::catalog::claude_models;
use hyprlayer_desktop::features::session::composer::ResolvedChatAgent;
use hyprlayer_desktop::features::session::rows as transcript_rows;
use hyprlayer_desktop::features::session::tools::Naming;
use hyprlayer_desktop::features::statusbar::controls::{self, Facts, Picks, Sources};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};

const SETTLE: Duration = Duration::from_secs(30);

const REVIEWER_MD: &str = "\
---
name: plan-reviewer
description: Reviews a plan for gaps before anyone builds it.
model: sonnet
effort: low
permissionMode: acceptEdits
---
Review plans thoroughly.
";

const UTF8_MD: &str = "\
---
name: café-рецензент
description: Checks internationalized strings.
model: haiku
effort: medium
---
Check unicode text.
";

const LONG_MD: &str = "\
---
name: payments-contract-and-migration-reviewer-extra-long
description: Checks payment contracts and schema migrations.
---
Check payment migrations.
";

const DRAFT_MD: &str = "\
---
name: draft-agent
description: Not published yet.
---
Draft prompt.
";

const GUARDED_MD: &str = "\
---
name: guarded-agent
description: Offline agent with protections.
---
Offline prompt.
";

const BROKEN_MD: &str = "\
---
- not a yaml mapping
---
Broken prompt.
";

const BYPASS_MD: &str = "\
---
name: bypass-agent
description: User agent with bypass permissions.
permissionMode: bypassPermissions
---
Bypass prompt.
";

const PLUGIN_A_AUDITOR_MD: &str = "\
---
name: code-auditor
description: Reviews code style before merge.
---
Review code style.
";

const PLUGIN_B_AUDITOR_MD: &str = "\
---
name: code-auditor
description: Audits release safety before tagging.
---
Audit release safety.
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
                if Some(tab["id"].as_u64()).flatten() == active
                    && !tab["view"]["composer"].is_null()
                {
                    return tab["view"]["composer"].clone();
                }
            }
        }
    }
    Value::Null
}

fn chip_names(dump: &Value) -> Vec<String> {
    composer(dump)["agentChips"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|c| c["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn chip_ranges(dump: &Value) -> Vec<(u64, u64)> {
    composer(dump)["agentChips"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|c| Some((c["start"].as_u64()?, c["end"].as_u64()?)))
                .collect()
        })
        .unwrap_or_default()
}

fn agent_block_msg(dump: &Value) -> Option<String> {
    composer(dump)["agentBlock"]["message"]
        .as_str()
        .map(str::to_string)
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

fn menu_details(dump: &Value) -> Vec<String> {
    composer(dump)["menu"]["details"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|r| r.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn verify_claude_default_model_override() {
    let fallback = claude_models(None);
    let live_probe = [
        ClaudeModel {
            flag: None,
            resolved_model: Some("claude-opus-5".into()),
            display_name: "Default (recommended)".into(),
            description: Some("Opus 5".into()),
            supported_effort_levels: vec!["low".into(), "medium".into(), "high".into()],
            supports_fast_mode: false,
            disabled: false,
        },
        ClaudeModel {
            flag: Some("sonnet".into()),
            resolved_model: Some("claude-sonnet-4-6".into()),
            display_name: "Sonnet".into(),
            description: Some("Sonnet 4.6".into()),
            supported_effort_levels: vec!["low".into(), "medium".into(), "high".into()],
            supports_fast_mode: false,
            disabled: false,
        },
    ];
    let live = claude_models(Some(&live_probe));
    let agent = ResolvedChatAgent {
        key: "project:.claude/agents/plan-reviewer.md".into(),
        name: "plan-reviewer".into(),
        harness: None,
        claude_model: Some("sonnet".into()),
        harness_models: Default::default(),
        effort: Some("low".into()),
        permission_mode: None,
    };
    let facts_with_agent = Facts {
        lead_harness: None,
        starts_lead: false,
        started: false,
        row: None,
        entry: None,
        stage: Stage::General,
        agent: Some(&agent),
    };
    let facts_plain = Facts {
        agent: None,
        ..facts_with_agent
    };
    let fallback_sources = Sources {
        settings: None,
        claude: &fallback,
        claude_answered: false,
        codex: &[],
        antigravity: &[],
        opencode: &[],
        binaries: &[],
        antigravity_supported: false,
        antigravity_lead_supported: false,
    };
    let live_sources = Sources {
        claude: &live,
        claude_answered: true,
        ..fallback_sources
    };

    let unpicked = controls::resolve(&Picks::default(), facts_with_agent, live_sources);
    assert_eq!(
        unpicked.agent_overrides.model, None,
        "unpicked model stays None so the server uses the agent's model"
    );
    assert_eq!(unpicked.launch.model.as_deref(), Some("sonnet"));

    let picked_live_default = controls::resolve(
        &Picks {
            model: Some("opus".into()),
            ..Picks::default()
        },
        facts_with_agent,
        live_sources,
    );
    assert_eq!(
        picked_live_default.agent_overrides.model.as_deref(),
        Some("default"),
        "picking live flagless Default sends \"default\" override"
    );

    let picked_fallback_default = controls::resolve(
        &Picks {
            model: Some("opus".into()),
            ..Picks::default()
        },
        facts_with_agent,
        fallback_sources,
    );
    assert_eq!(
        picked_fallback_default.agent_overrides.model.as_deref(),
        Some("default"),
        "picking fallback flagless Default sends \"default\" override"
    );

    let picked_explicit = controls::resolve(
        &Picks {
            model: Some("sonnet".into()),
            ..Picks::default()
        },
        facts_with_agent,
        live_sources,
    );
    assert_eq!(
        picked_explicit.agent_overrides.model.as_deref(),
        Some("sonnet"),
        "picking explicit Claude model sends its flag"
    );

    let plain_default = controls::resolve(
        &Picks {
            model: Some("opus".into()),
            ..Picks::default()
        },
        facts_plain,
        live_sources,
    );
    assert_eq!(
        plain_default.launch.model, None,
        "non-agent chat keeps launch.model None for Default"
    );
}

fn verify_first_agent_message_rules() {
    let ctx = transcript_rows::Ctx {
        self_id: Some("me"),
        busy: false,
        naming: Naming {
            harness: None,
            mcp_servers: &[],
            cwd: None,
            titles: None,
        },
        harness_label: "Claude",
        auth_open: None,
        compacting: false,
        agents: None,
        letters: None,
        replaced: false,
    };
    let make_user = |id: &str,
                     text: &str,
                     stage: Option<&str>,
                     prompt_name: Option<&str>,
                     author: Option<ClientRef>| TranscriptItem {
        id: id.into(),
        seq: None,
        kind: ItemKind::User {
            text: text.into(),
            stage: stage.map(str::to_string),
            attachments: Vec::new(),
            created_at: None,
            prompt_name: prompt_name.map(str::to_string),
            client_message_id: None,
            author,
        },
    };
    let make_assistant = |id: &str| TranscriptItem {
        id: id.into(),
        seq: None,
        kind: ItemKind::Assistant {
            text: "ok".into(),
            streaming: false,
            auth_required: false,
            parent_id: None,
        },
    };

    let mut long = Vec::new();
    for i in 0..70 {
        long.push(make_user(
            &format!("u{i}"),
            &format!("turn {i}"),
            None,
            None,
            None,
        ));
        long.push(make_assistant(&format!("a{i}")));
    }
    let tail = transcript_rows::build(&long, None, None, ctx);
    assert!(tail.start > 0, "long transcript slices older turns");
    assert!(
        tail.first_agent_message_id.is_none(),
        "no agent chip when turn 1 is behind Show earlier turns: {:?}",
        tail.first_agent_message_id
    );
    let loaded = transcript_rows::build(&long, Some("u0"), None, ctx);
    assert_eq!(loaded.start, 0);
    assert_eq!(
        loaded.first_agent_message_id.as_deref(),
        Some("u0"),
        "agent chip returns once turn 1 is loaded"
    );

    let from_received = vec![
        TranscriptItem {
            id: "r0".into(),
            seq: None,
            kind: ItemKind::Received {
                from: "Lead".into(),
                text: "do this".into(),
                agent_id: None,
                address: None,
                created_at: None,
            },
        },
        make_user("u1", "follow up", None, None, None),
    ];
    assert!(
        transcript_rows::build(&from_received, None, None, ctx)
            .first_agent_message_id
            .is_none(),
        "first message from another agent (Received) never chips turn 1 or turn 2"
    );

    let from_agent_user = vec![
        make_user(
            "u0",
            "[from agent \"Lead\" · 123]\n\ndo this",
            None,
            None,
            None,
        ),
        make_user("u1", "follow up", None, None, None),
    ];
    assert!(
        transcript_rows::build(&from_agent_user, None, None, ctx)
            .first_agent_message_id
            .is_none(),
        "first message parsed as incoming agent message never chips turn 1 or turn 2"
    );

    let from_system = vec![
        make_user("u0", "goal prompt", None, Some("hyprlayer:goal"), None),
        make_user("u1", "follow up", None, None, None),
    ];
    assert!(
        transcript_rows::build(&from_system, None, None, ctx)
            .first_agent_message_id
            .is_none(),
        "system prompt never chips turn 1 or turn 2"
    );

    let after_rewound = vec![
        TranscriptItem {
            id: "rw0".into(),
            seq: None,
            kind: ItemKind::Rewound,
        },
        make_user("u1", "after rewind", None, None, None),
    ];
    assert!(
        transcript_rows::build(&after_rewound, None, None, ctx)
            .first_agent_message_id
            .is_none(),
        "message after Rewound boundary with no earlier turn gets no chip"
    );

    let stage_first = vec![make_user("u0", "plan this", Some("plan"), None, None)];
    assert_eq!(
        transcript_rows::build(&stage_first, None, None, ctx)
            .first_agent_message_id
            .as_deref(),
        Some("u0"),
        "stage prompt started by person keeps agent chip on first message"
    );
}

#[test]
fn gpui_chat_agent() {
    verify_claude_default_model_override();
    verify_first_agent_message_rules();
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    goal_stub::control(&sandbox, "lifecycle", "");
    let user_agents_dir = sandbox.home.join(".claude").join("agents");
    std::fs::create_dir_all(&user_agents_dir).expect("create user agents dir");
    std::fs::write(user_agents_dir.join("bypass-agent.md"), BYPASS_MD)
        .expect("write bypass user agent");

    let mut j = Journey::new("gpui_chat_agent", &sandbox);
    let repo = sandbox.fixture_repo(
        "demo",
        &[
            ("README.md", "# demo\n"),
            (".claude/agents/plan-reviewer.md", REVIEWER_MD),
            (".claude/agents/utf8-agent.md", UTF8_MD),
            (".claude/agents/long-agent.md", LONG_MD),
            (".claude/agents/draft-agent.md", DRAFT_MD),
            (".claude/agents/guarded-agent.md", GUARDED_MD),
            (".claude/agents/broken-agent.md", BROKEN_MD),
        ],
    );

    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    io.handle().block_on(async {
        let current = j
            .call(&client, Request::GetAppSettings {})
            .await
            .expect("get_app_settings");
        let mut settings: AppSettings = serde_json::from_value(current).expect("decode settings");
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
        let agents: Vec<hyprlayer_core::agents::AgentFile> =
            serde_json::from_value(agents_val).expect("decode agents");
        for a in &agents {
            let key = overlay_key(a, project_root);
            if a.name == "draft-agent" {
                settings.agents.overlays.insert(
                    key,
                    AgentOverlay {
                        status: Some(AgentStatus::Draft),
                        ..Default::default()
                    },
                );
            } else if a.name == "guarded-agent" {
                settings.agents.overlays.insert(
                    key,
                    AgentOverlay {
                        harness: Some(Harness::Opencode),
                        network: Some(false),
                        ..Default::default()
                    },
                );
            }
        }
        j.call(&client, Request::SetAppSettings { settings })
            .await
            .expect("set_app_settings");
    });

    let ws_wt = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Feature"));
    let ws_wt_id = text(&ws_wt, "/item/id");
    let ws_main = io.handle().block_on(async {
        j.call(
            &client,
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
        .expect("create inplace workstream")
    });
    let ws_main_id = text(&ws_main, "/item/id");

    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    let ws_wt_row = format!("workstreams:{ws_wt_id}");
    let ws_main_row = format!("workstreams:{ws_main_id}");
    let (ready, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == "connected" && painted(d, &project_row)
    });
    assert!(ready, "connected and project listed");
    assert!(shell.click(&project_row));
    let (listed, _) = shell.wait(SETTLE, |d| {
        painted(d, &ws_wt_row) && painted(d, &ws_main_row)
    });
    assert!(listed, "workstreams listed");
    assert!(shell.click(&ws_wt_row));
    let (opened, _) = shell.wait(SETTLE, |d| painted(d, "composer:input"));
    assert!(opened, "composer painted");

    assert!(shell.click("composer:attach"));
    let (attach_open, _) = shell.wait(SETTLE, |d| painted(d, "composer:attach:agent"));
    assert!(attach_open, "+ menu shows Add agent row");
    assert!(shell.click("composer:attach:agent"));
    let (at_open, d) = shell.wait(SETTLE, |d| {
        painted(d, "composer:menu:edit-agents")
            && menu_rows(d).iter().any(|r| r.contains("plan-reviewer"))
    });
    assert!(at_open, "@ menu opens with AGENTS above FILES");
    let rows = menu_rows(&d);
    let first_agent = rows.iter().position(|r| r.contains("plan-reviewer"));
    let first_file = rows.iter().position(|r| r.contains("README.md"));
    let agents_above_files = match (first_agent, first_file) {
        (Some(a), Some(f)) => a < f,
        (Some(_), None) => true,
        _ => false,
    };
    assert!(agents_above_files, "agents listed above files: {rows:?}");
    let draft_hidden = !rows.iter().any(|r| r == "@draft-agent");
    assert!(
        draft_hidden,
        "draft agent hidden in new-chat @ list: {rows:?}"
    );
    let broken_listed = rows.iter().any(|r| r == "@broken-agent");
    assert!(
        broken_listed,
        "broken agent stays listed in new-chat @ list: {rows:?}"
    );

    assert!(shell.click("composer:send"));
    shell.next_frames(4);
    assert!(
        shell.dump()["session"].is_null(),
        "clicking Send with bare @ does not start a session"
    );

    assert!(shell.click("composer:input"));
    shell.clear_field();
    shell.type_text("@plan-rev");
    let (filtered, _) = shell.wait(SETTLE, |d| {
        menu_rows(d)
            .first()
            .is_some_and(|r| r.contains("plan-reviewer"))
    });
    assert!(filtered, "filtered to plan-reviewer");
    shell.key("enter");
    let (picked, d) = shell.wait(SETTLE, |d| {
        chip_names(d) == vec!["plan-reviewer".to_string()]
            && d["shell"]["controls"]["permission"]["mode"] == "acceptEdits"
            && d["shell"]["controls"]["effort"]["active"] == "low"
            && d["shell"]["controls"]["model"]["active"]
                .as_str()
                .is_some_and(|m| m.contains("sonnet"))
    });
    assert!(
        picked,
        "Enter picked agent without sending and updated bar: {}",
        d["shell"]["controls"]
    );
    assert!(d["session"].is_null(), "Enter did not send the message");
    assert!(shell.click("composer:send"));
    shell.next_frames(4);
    assert!(
        shell.dump()["session"].is_null(),
        "clicking Send with chip only does not start a session"
    );

    assert!(shell.click("status:effort"));
    let (effort_open, _) = shell.wait(SETTLE, |d| painted(d, "status:effort:high"));
    assert!(effort_open, "effort menu opened");
    assert!(shell.click("status:effort:high"));
    let (effort_picked, _) = shell.wait(SETTLE, |d| {
        d["shell"]["controls"]["effort"]["active"] == "high"
    });
    assert!(effort_picked, "person override applied");

    shell.type_text("@caf");
    let (utf8_menu, _) = shell.wait(SETTLE, |d| {
        menu_rows(d)
            .first()
            .is_some_and(|r| r.contains("café-рецензент"))
    });
    assert!(utf8_menu, "utf8 agent listed");
    shell.key("enter");
    let (replaced, d) = shell.wait(SETTLE, |d| {
        chip_names(d) == vec!["café-рецензент".to_string()]
            && d["shell"]["controls"]["effort"]["active"] == "high"
    });
    assert!(
        replaced,
        "second pick replaced first chip while keeping person effort override: {}",
        composer(&d)
    );
    shell.key("home");
    shell.type_text("Hi ");
    let (shifted, d) = shell.wait(SETTLE, |d| {
        let ranges = chip_ranges(d);
        let c = composer(d);
        let text = c["text"].as_str().unwrap_or_default();
        ranges.first().is_some_and(|&(s, e)| {
            s == 3
                && e as usize == 3 + "café-рецензент".len()
                && text.starts_with("Hi café-рецензент")
        })
    });
    assert!(
        shifted,
        "multi-byte chip range shifted accurately after edit before chip: {}",
        composer(&d)
    );

    shell.key("end");
    shell.type_text("@payments-contract");
    let (long_menu, _) = shell.wait(SETTLE, |d| {
        menu_rows(d)
            .first()
            .is_some_and(|r| r.contains("payments-contract-and-migration-reviewer-extra-long"))
    });
    assert!(long_menu, "long agent listed");
    shell.key("enter");
    let (long_picked, d) = shell.wait(SETTLE, |d| {
        chip_names(d) == vec!["payments-contract-and-migration-reviewer-extra-long".to_string()]
    });
    assert!(long_picked, "long agent picked");
    let long_chip_id = composer(&d)["agentChips"][0]["key"]
        .as_str()
        .map(|k| format!("composer:agent-chip:{k}"))
        .expect("long chip key");
    let long_bounds = shell.bounds_of(&long_chip_id).expect("long chip bounds");
    assert!(
        f32::from(long_bounds.size.width) <= 181.0,
        "long chip capped at 180px, got {:?}",
        long_bounds.size
    );

    assert!(shell.click(&long_chip_id));
    let (removed_click, _) = shell.wait(SETTLE, |d| chip_names(d).is_empty());
    assert!(removed_click, "clicking chip removed it");

    shell.clear_field();
    shell.type_text("@plan-rev");
    let (bs_menu, _) = shell.wait(SETTLE, |d| {
        menu_rows(d)
            .first()
            .is_some_and(|r| r.contains("plan-reviewer"))
    });
    assert!(bs_menu, "plan-reviewer listed for backspace check");
    shell.key("enter");
    let (bs_picked, _) = shell.wait(SETTLE, |d| {
        chip_names(d) == vec!["plan-reviewer".to_string()]
    });
    assert!(bs_picked, "plan-reviewer picked for backspace check");
    shell.key("backspace");
    shell.key("backspace");
    let (removed_bs, d) = shell.wait(SETTLE, |d| {
        chip_names(d).is_empty() && composer(d)["text"].as_str().unwrap_or_default().is_empty()
    });
    assert!(
        removed_bs,
        "one Backspace after trailing space removes whole chip: {}",
        composer(&d)
    );

    shell.clear_field();
    shell.ask(json!({ "op": "clipboard", "text": "@plan-reviewer hello" }));
    shell.ask(json!({ "op": "paste" }));
    let (pasted, d) = shell.wait(SETTLE, |d| {
        composer(d)["text"]
            .as_str()
            .is_some_and(|t| t.contains("@plan-reviewer hello"))
    });
    assert!(pasted, "pasted text inserted");
    assert!(
        chip_names(&d).is_empty(),
        "pasting @plan-reviewer never creates a chip"
    );

    shell.clear_field();
    shell.type_text("@broken-agent");
    let (broken_menu, _) = shell.wait(SETTLE, |d| {
        menu_rows(d).first().is_some_and(|r| r == "@broken-agent")
    });
    assert!(broken_menu, "broken agent listed");
    shell.key("enter");
    let (broken_blocked, d) = shell.wait(SETTLE, |d| {
        painted(d, "composer:agent-warn")
            && agent_block_msg(d).is_some_and(|m| m.contains("broken file"))
    });
    assert!(broken_blocked, "broken agent blocks Send: {}", composer(&d));

    shell.type_text("@guarded-agent");
    let (guarded_menu, _) = shell.wait(SETTLE, |d| {
        menu_rows(d)
            .first()
            .is_some_and(|r| r.contains("guarded-agent"))
    });
    assert!(guarded_menu, "guarded agent listed");
    shell.key("enter");
    let (guarded_blocked, d) = shell.wait(SETTLE, |d| {
        agent_block_msg(d).is_some_and(|m| m.contains("can't keep this agent offline"))
    });
    assert!(
        guarded_blocked,
        "protected agent blocks Send: {}",
        composer(&d)
    );

    shell.clear_field();
    shell.type_text("@plan-rev");
    let (rev_menu, _) = shell.wait(SETTLE, |d| {
        menu_rows(d)
            .first()
            .is_some_and(|r| r.contains("plan-reviewer"))
    });
    assert!(rev_menu, "plan-reviewer listed");
    shell.key("enter");
    shell.type_text("Check the cache plan");
    let (drafted, _) = shell.wait(SETTLE, |d| {
        chip_names(d) == vec!["plan-reviewer".to_string()]
            && composer(d)["text"]
                .as_str()
                .is_some_and(|t| t.contains("Check the cache plan"))
    });
    assert!(drafted, "draft with chip ready before restart");

    assert!(shell.click("composer:goal"));
    let (goal_stripped, d_goal) = shell.wait(SETTLE, |d| {
        d["shell"]["tabs"]["panes"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
            .any(|t| {
                t["kind"] == "goal"
                    && t["key"].as_str().is_some_and(|k| {
                        k.contains("\"text\":\"Check the cache plan\"")
                            && !k.contains("plan-reviewer")
                    })
            })
    });
    assert!(
        goal_stripped,
        "starting a goal from a new chat strips agent chip name: {}",
        d_goal["shell"]["tabs"]
    );
    shell.chord("tab.close");
    let (back_after_goal, _) = shell.wait(SETTLE, |d| {
        chip_names(d) == vec!["plan-reviewer".to_string()]
    });
    assert!(
        back_after_goal,
        "returned to new chat tab after closing goal"
    );

    let mut shell = shell.relaunch(&io, &sandbox);
    let (reconnected, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == "connected" && painted(d, &project_row)
    });
    assert!(reconnected, "reconnected after relaunch");
    assert!(shell.click(&project_row));
    let (relisted, _) = shell.wait(SETTLE, |d| {
        painted(d, &ws_wt_row) && painted(d, &ws_main_row)
    });
    assert!(relisted, "workstreams listed after relaunch");
    assert!(shell.click(&ws_wt_row));
    let (restored, d) = shell.wait(SETTLE, |d| {
        chip_names(d) == vec!["plan-reviewer".to_string()]
            && composer(d)["text"]
                .as_str()
                .is_some_and(|t| t.contains("Check the cache plan"))
    });
    assert!(
        restored,
        "draft text and chip survived app restart: {}",
        composer(&d)
    );
    let client_config_dir = shell
        .tour_file()
        .parent()
        .expect("client config dir")
        .to_path_buf();
    let plain_drafts: std::collections::BTreeMap<String, String> = serde_json::from_slice(
        &std::fs::read(client_config_dir.join("native-drafts.json"))
            .expect("read native-drafts.json"),
    )
    .expect("native-drafts.json stays a plain string map for older apps");
    let plain_drafts_valid = plain_drafts
        .values()
        .any(|v| v.contains("Check the cache plan"));
    assert!(
        plain_drafts_valid,
        "native-drafts.json holds plain text: {plain_drafts:?}"
    );

    assert!(shell.click(&ws_main_row));
    let (main_ready, _) = shell.wait(SETTLE, |d| painted(d, "composer:input"));
    assert!(main_ready, "main workstream composer open");
    shell.type_text("@bypass-agent");
    let (bypass_menu, _) = shell.wait(SETTLE, |d| {
        menu_rows(d)
            .first()
            .is_some_and(|r| r.contains("bypass-agent"))
    });
    assert!(bypass_menu, "bypass agent listed on main");
    shell.key("enter");
    let (bypass_blocked, d) = shell.wait(SETTLE, |d| {
        agent_block_msg(d).is_some_and(|m| m.contains("only allowed inside a git worktree"))
    });
    assert!(
        bypass_blocked,
        "agent bypass blocked outside worktree: {}",
        composer(&d)
    );
    assert!(shell.click("status:permission"));
    let (perm_open, _) = shell.wait(SETTLE, |d| painted(d, "status:permission:acceptEdits"));
    assert!(perm_open, "permission menu open");
    assert!(shell.click("status:permission:acceptEdits"));
    let (bypass_unblocked, _) = shell.wait(SETTLE, |d| agent_block_msg(d).is_none());
    assert!(
        bypass_unblocked,
        "person picking permission mode unblocks agent bypass"
    );

    assert!(shell.click(&ws_wt_row));
    let (back_to_wt, _) = shell.wait(SETTLE, |d| {
        chip_names(d) == vec!["plan-reviewer".to_string()]
    });
    assert!(back_to_wt, "returned to worktree tab with restored chip");
    assert!(shell.click("composer:send"));
    let (started, d) = shell.wait(SETTLE, |d| {
        !d["session"].is_null()
            && d["session"]["rows"]
                .as_array()
                .is_some_and(|r| !r.is_empty())
    });
    assert!(started, "chat started with plan-reviewer: {}", d["session"]);
    let session_id = d["session"]["id"]
        .as_str()
        .expect("started session id")
        .to_string();
    let (bar_and_transcript, d_run) = shell.wait(SETTLE, |d| {
        painted(d, "status:agent")
            && painted(d, "transcript:agent-chip")
            && d["shell"]["controls"]["agent"]["name"] == "plan-reviewer"
    });
    assert!(
        bar_and_transcript,
        "running chat shows status:agent icon and first-message transcript:agent-chip: {}",
        d_run["shell"]["controls"]
    );
    let agent_tip = shell.hover_tips("status:agent");
    let tip_has_name = agent_tip.iter().any(|t| t == "plan-reviewer");
    assert!(
        tip_has_name,
        "status:agent tooltip shows agent name: {agent_tip:?}"
    );
    let (first_turn_seen, _) = shell.wait(SETTLE, |_| {
        let lines = goal_stub::stdin(&sandbox, &session_id);
        lines
            .iter()
            .any(|v| v.to_string().contains("Check the cache plan"))
    });
    assert!(first_turn_seen, "first turn reached stub");
    let first_lines = goal_stub::stdin(&sandbox, &session_id);
    let no_mention_on_start = first_lines
        .iter()
        .all(|v| !v.to_string().contains("plan-reviewer (agent)"));
    assert!(
        no_mention_on_start,
        "new chat agent never sent as helper mention: {first_lines:?}"
    );
    let argv = goal_stub::launches(&sandbox, &session_id);
    let launched_from_flags = argv.iter().any(|line| {
        line.contains("--permission-mode")
            && line.contains("acceptEdits")
            && line.contains("--effort")
            && line.contains("high")
            && !line.contains(" --agent ")
    });
    assert!(
        launched_from_flags,
        "server applied agent mode + person effort override via flags, never --agent: {argv:?}"
    );

    shell.type_text("@");
    let (running_menu_open, d_helpers) = shell.wait(SETTLE, |d| {
        menu_rows(d).iter().any(|r| r.contains("café-рецензент"))
    });
    assert!(running_menu_open, "running Claude chat opens helper menu");
    let running_rows = menu_rows(&d_helpers);
    let running_filtered = running_rows.iter().any(|r| r.contains("café-рецензент"))
        && !running_rows.iter().any(|r| r.contains("plan-reviewer"))
        && !running_rows.iter().any(|r| r.contains("draft-agent"))
        && running_rows.iter().any(|r| r.contains("guarded-agent")) == !cfg!(windows)
        && !running_rows.iter().any(|r| r.contains("broken-agent"));
    assert!(
        running_filtered,
        "running Claude chat filters out self, draft, guarded, broken helpers: {running_rows:?}"
    );
    assert!(shell.click("composer:input"));
    shell.clear_field();
    shell.type_text("Ask @caf");
    let (helper_menu, _) = shell.wait(SETTLE, |d| {
        menu_rows(d)
            .first()
            .is_some_and(|r| r.contains("café-рецензент"))
    });
    assert!(helper_menu, "running Claude chat offers runnable helper");
    shell.key("enter");
    shell.type_text("to help with this");
    assert!(shell.click("composer:send"));
    let (helper_sent, _) = shell.wait(SETTLE, |_| {
        let lines = goal_stub::stdin(&sandbox, &session_id);
        lines.iter().any(|v| {
            let s = v.to_string();
            s.contains("Ask @\\\"café-рецензент (agent)\\\" to help with this")
        })
    });
    assert!(
        helper_sent,
        "running Claude chat serialized mid-sentence helper chip as quoted mention"
    );
    let (helper_chip_painted, d_helper_row) = shell.wait(SETTLE, |d| {
        d["painted"].as_array().is_some_and(|p| {
            p.iter().any(|v| {
                v.as_str()
                    .is_some_and(|s| s.starts_with("transcript:helper-chip:"))
            })
        })
    });
    assert!(
        helper_chip_painted,
        "running chat renders helper mention as inline chip in transcript"
    );
    let helper_row_id = d_helper_row["session"]["rows"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .rfind(|r| r["kind"] == "user")
                .and_then(|r| r["id"].as_str())
                .map(str::to_string)
        })
        .expect("helper user row id");
    assert!(shell.click(&format!("row:{helper_row_id}:copy")));
    let (helper_copy_raw, d_copy) = shell.wait(SETTLE, |d| {
        d["effects"].as_array().is_some_and(|e| {
            e.iter().any(|op| {
                op["op"] == "copy"
                    && op["text"] == "Ask @\"café-рецензент (agent)\" to help with this"
            })
        })
    });
    assert!(
        helper_copy_raw,
        "copying helper message copies exact raw sent mention: {}",
        d_copy["effects"]
    );
    let (turn2_idle, _) = shell.wait(SETTLE, |d| {
        d["session"]["streaming"] == false && !painted(d, "composer:stop")
    });
    assert!(turn2_idle, "helper turn settled before slow turn");

    goal_stub::control(&sandbox, "slow", "");
    assert!(shell.click("composer:input"));
    shell.type_text("slow turn one");
    assert!(shell.click("composer:send"));
    let (slow_one, _) = shell.wait(SETTLE, |d| painted(d, "composer:stop"));
    assert!(slow_one, "slow turn one running");
    shell.type_text("@caf");
    let (q_menu, _) = shell.wait(SETTLE, |d| {
        menu_rows(d)
            .first()
            .is_some_and(|r| r.contains("café-рецензент"))
    });
    assert!(q_menu, "helper menu opened during busy turn");
    shell.key("enter");
    shell.type_text("queued helper work");
    assert!(shell.click("composer:send"));
    let (queued_chip_painted, _) =
        shell.wait(SETTLE, |d| painted(d, "transcript:helper-chip:queued#0:0"));
    assert!(
        queued_chip_painted,
        "queued message renders helper mention as inline chip"
    );
    assert!(shell.click("composer:stop"));
    goal_stub::clear(&sandbox, "slow");
    let (handed_back_chip, d_hb1) = shell.wait(SETTLE, |d| {
        !painted(d, "composer:stop")
            && chip_names(d) == vec!["café-рецензент".to_string()]
            && composer(d)["text"]
                .as_str()
                .is_some_and(|t| t.contains("queued helper work"))
    });
    assert!(
        handed_back_chip,
        "stop hand-back restores helper as chip while agent exists: {}",
        composer(&d_hb1)
    );

    assert!(shell.click("composer:input"));
    shell.clear_field();
    goal_stub::control(&sandbox, "slow", "");
    shell.type_text("slow turn two");
    assert!(shell.click("composer:send"));
    let (slow_two, _) = shell.wait(SETTLE, |d| painted(d, "composer:stop"));
    assert!(slow_two, "slow turn two running");
    shell.type_text("@payments-contract");
    let (q_menu2, _) = shell.wait(SETTLE, |d| {
        menu_rows(d)
            .first()
            .is_some_and(|r| r.contains("payments-contract-and-migration-reviewer-extra-long"))
    });
    assert!(q_menu2, "long helper menu opened during busy turn");
    shell.key("enter");
    shell.type_text("deleted helper work");
    assert!(shell.click("composer:send"));
    let (queued_chip2, _) = shell.wait(SETTLE, |d| painted(d, "transcript:helper-chip:queued#0:0"));
    assert!(queued_chip2, "second queued helper rendered chip");
    let wt_path = text(&ws_wt, "/item/worktreePath");
    let _ = std::fs::remove_file(Path::new(&wt_path).join(".claude/agents/long-agent.md"));
    let _ = std::fs::remove_file(Path::new(&project).join(".claude/agents/long-agent.md"));
    assert!(shell.click("composer:stop"));
    goal_stub::clear(&sandbox, "slow");
    let (handed_back_plain, d_hb2) = shell.wait(SETTLE, |d| {
        !painted(d, "composer:stop")
            && chip_names(d).is_empty()
            && composer(d)["text"].as_str().is_some_and(|t| {
                t.contains("@\"payments-contract-and-migration-reviewer-extra-long (agent)\" deleted helper work")
            })
    });
    assert!(
        handed_back_plain,
        "stop hand-back falls back to plain text when helper deleted: {}",
        composer(&d_hb2)
    );
    shell.clear_field();

    assert!(shell.click("status:agent"));
    let (opened_in_workshop, _) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == "workshop" && painted(d, "workshop")
    });
    assert!(opened_in_workshop, "clicking status:agent opens Workshop");

    assert!(shell.click(&project_row));
    let (back_ws_listed, _) = shell.wait(SETTLE, |d| painted(d, &ws_wt_row));
    assert!(back_ws_listed, "workstream listed from Workshop");
    assert!(shell.click(&ws_wt_row));
    let (back_running, _) = shell.wait(SETTLE, |d| {
        painted(d, "status:agent") && painted(d, "transcript:agent-chip")
    });
    assert!(back_running, "returned to running chat");
    let wt_path = text(&ws_wt, "/item/worktreePath");
    let _ = std::fs::remove_file(Path::new(&wt_path).join(".claude/agents/plan-reviewer.md"));
    let _ = std::fs::remove_file(Path::new(&project).join(".claude/agents/plan-reviewer.md"));
    assert!(shell.click("status:agent"));
    let (missing_toast, d_toast) = shell.wait(SETTLE, |d| {
        d["shell"]["toast"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("plan-reviewer") && m.contains("no longer exists"))
    });
    assert!(
        missing_toast,
        "clicking deleted agent in bar shows plain toast: {}",
        d_toast["shell"]["toast"]
    );
    let _ = std::fs::write(
        Path::new(&wt_path).join(".claude/agents/plan-reviewer.md"),
        REVIEWER_MD,
    );
    let _ = std::fs::write(
        Path::new(&project).join(".claude/agents/plan-reviewer.md"),
        REVIEWER_MD,
    );

    let first_user_id = shell.dump()["session"]["rows"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|r| r["kind"] == "user")
                .and_then(|r| r["id"].as_str())
                .map(str::to_string)
        })
        .expect("first user row id");
    assert!(shell.click(&format!("row:{first_user_id}:rewind")));
    let (rewound_first, d_rw) = shell.wait(SETTLE, |d| {
        d["session"].is_null()
            && chip_names(d) == vec!["plan-reviewer".to_string()]
            && composer(d)["text"]
                .as_str()
                .is_some_and(|t| t.contains("Check the cache plan"))
    });
    assert!(
        rewound_first,
        "rewinding first message resets tab and restores agent chip: {}",
        composer(&d_rw)
    );
    let rw_chip = composer(&d_rw)["agentChips"][0]["key"]
        .as_str()
        .map(|k| format!("composer:agent-chip:{k}"))
        .expect("rewound chip key");
    assert!(shell.click(&rw_chip));
    let (rw_cleared_chip, _) = shell.wait(SETTLE, |d| chip_names(d).is_empty());
    assert!(rw_cleared_chip, "removed restored chip after rewind");
    assert!(shell.click("composer:send"));
    let (plain_after_rewind, d_plain) = shell.wait(SETTLE, |d| {
        !d["session"].is_null()
            && d["session"]["rows"]
                .as_array()
                .is_some_and(|r| !r.is_empty())
    });
    assert!(
        plain_after_rewind
            && !painted(&d_plain, "transcript:agent-chip")
            && !painted(&d_plain, "status:agent"),
        "resending without chip after rewind has no agent chip or bar icon"
    );
    assert!(shell.click("composer:clear"));
    let (clear_dlg, _) = shell.wait(SETTLE, |d| painted(d, "clear-context-confirm"));
    assert!(clear_dlg, "clear context dialog opened");
    assert!(shell.click("clear-context-confirm"));
    let (cleared_clean, d_clr) = shell.wait(SETTLE, |d| {
        d["session"].is_null() && painted(d, "composer:input")
    });
    assert!(
        cleared_clean && chip_names(&d_clr).is_empty() && !painted(&d_clr, "status:agent"),
        "Clear leaves fresh chat with no stale agent chip or bar badge"
    );

    let plugins_dir = sandbox.home.join(".claude").join("plugins");
    let plugin_a_dir = plugins_dir.join("review-pack");
    let plugin_b_dir = plugins_dir.join("ship-kit");
    std::fs::create_dir_all(plugin_a_dir.join("agents")).expect("create plugin a agents dir");
    std::fs::create_dir_all(plugin_b_dir.join("agents")).expect("create plugin b agents dir");
    std::fs::write(
        plugin_a_dir.join("agents").join("code-auditor.md"),
        PLUGIN_A_AUDITOR_MD,
    )
    .expect("write plugin a code-auditor");
    std::fs::write(
        plugin_b_dir.join("agents").join("code-auditor.md"),
        PLUGIN_B_AUDITOR_MD,
    )
    .expect("write plugin b code-auditor");
    std::fs::write(
        plugins_dir.join("installed_plugins.json"),
        serde_json::to_string_pretty(&json!({
            "plugins": {
                "review-pack@local": [{ "installPath": plugin_a_dir.to_string_lossy() }],
                "ship-kit@local": [{ "installPath": plugin_b_dir.to_string_lossy() }],
            }
        }))
        .expect("serialize installed_plugins.json"),
    )
    .expect("write installed_plugins.json");
    assert!(shell.click("composer:input"));
    shell.clear_field();
    shell.type_text("@");
    let (collision_open, d_col) = shell.wait(SETTLE, |d| {
        menu_rows(d)
            .iter()
            .filter(|r| r.as_str() == "@code-auditor")
            .count()
            == 2
    });
    assert!(
        collision_open,
        "colliding code-auditor listed twice in @ menu: {:?}",
        menu_rows(&d_col)
    );
    let col_rows = menu_rows(&d_col);
    let col_details = menu_details(&d_col);
    let col_auditor_details: Vec<&str> = col_rows
        .iter()
        .zip(col_details.iter())
        .filter(|(r, _)| r.as_str() == "@code-auditor")
        .map(|(_, detail)| detail.as_str())
        .collect();
    let utf8_detail = col_rows
        .iter()
        .zip(col_details.iter())
        .find(|(r, _)| r.as_str() == "@café-рецензент")
        .map(|(_, detail)| detail.as_str())
        .unwrap_or_default();
    let collision_disambiguated = col_auditor_details
        .iter()
        .any(|d| d.starts_with("review-pack · "))
        && col_auditor_details
            .iter()
            .any(|d| d.starts_with("ship-kit · "))
        && !utf8_detail.starts_with("project · ")
        && !utf8_detail.starts_with("user · ")
        && utf8_detail.contains("Checks internationalized strings.");
    assert!(
        collision_disambiguated,
        "only colliding agents show origin in grey detail: colliding={col_auditor_details:?}, unique={utf8_detail:?}"
    );
    let first_col_idx = col_rows
        .iter()
        .position(|r| r == "@code-auditor")
        .expect("first code-auditor row");
    let expected_origin = if col_details
        .get(first_col_idx)
        .is_some_and(|d| d.starts_with("review-pack · "))
    {
        "review-pack"
    } else {
        "ship-kit"
    };
    assert!(shell.click(&format!("composer:suggestion:{first_col_idx}")));
    let (col_picked, d_col_pick) = shell.wait(SETTLE, |d| {
        chip_names(d) == vec!["code-auditor".to_string()]
    });
    assert!(col_picked, "picked colliding code-auditor");
    let col_chip_id = composer(&d_col_pick)["agentChips"][0]["key"]
        .as_str()
        .map(|k| format!("composer:agent-chip:{k}"))
        .expect("colliding chip key");
    let col_tip = shell.hover_tips(&col_chip_id);
    let col_tip_ok = col_tip
        .iter()
        .any(|t| t == &format!("code-auditor · {expected_origin}"));
    assert!(
        col_tip_ok,
        "colliding chip tooltip includes origin: {col_tip:?}"
    );
    shell.type_text("@caf");
    let (uniq_menu, _) = shell.wait(SETTLE, |d| {
        menu_rows(d)
            .first()
            .is_some_and(|r| r.contains("café-рецензент"))
    });
    assert!(uniq_menu, "unique agent listed while collision exists");
    shell.key("enter");
    let (uniq_picked, d_uniq_pick) = shell.wait(SETTLE, |d| {
        chip_names(d) == vec!["café-рецензент".to_string()]
    });
    assert!(uniq_picked, "picked unique agent");
    let uniq_chip_id = composer(&d_uniq_pick)["agentChips"][0]["key"]
        .as_str()
        .map(|k| format!("composer:agent-chip:{k}"))
        .expect("unique chip key");
    let uniq_tip = shell.hover_tips(&uniq_chip_id);
    let uniq_tip_ok = uniq_tip.iter().any(|t| t == "café-рецензент")
        && uniq_tip.iter().all(|t| !t.contains(" · "));
    assert!(
        uniq_tip_ok,
        "unique chip tooltip stays plain name: {uniq_tip:?}"
    );
    let _ = std::fs::remove_dir_all(&plugins_dir);
    assert!(shell.click(&uniq_chip_id));
    let (uniq_cleared, _) = shell.wait(SETTLE, |d| chip_names(d).is_empty());
    assert!(
        uniq_cleared,
        "cleared chip before default-model override check"
    );

    shell.chord("tab.new");
    let (def_tab_ready, _) = shell.wait(SETTLE, |d| {
        d["session"].is_null() && painted(d, "composer:input") && chip_names(d).is_empty()
    });
    assert!(
        def_tab_ready,
        "fresh tab opened for default-model override check"
    );
    assert!(shell.click("composer:input"));
    shell.clear_field();
    shell.type_text("@plan-rev");
    let (def_menu, _) = shell.wait(SETTLE, |d| {
        menu_rows(d).len() == 1 && menu_rows(d)[0] == "@plan-reviewer"
    });
    assert!(
        def_menu,
        "single plan-reviewer listed after removing duplicate"
    );
    shell.key("enter");
    let (def_picked, _) = shell.wait(SETTLE, |d| {
        chip_names(d) == vec!["plan-reviewer".to_string()]
            && d["shell"]["controls"]["model"]["active"]
                .as_str()
                .is_some_and(|m| m.contains("sonnet"))
    });
    assert!(def_picked, "agent sonnet shown before picking Default");
    assert!(shell.click("status:model"));
    let (model_menu_open, d_mm) = shell.wait(SETTLE, |d| {
        painted(d, "status:model:claude:default") || painted(d, "status:model:claude:opus")
    });
    assert!(model_menu_open, "model menu opened");
    let default_model_btn = if painted(&d_mm, "status:model:claude:default") {
        "status:model:claude:default"
    } else {
        "status:model:claude:opus"
    };
    assert!(shell.click(default_model_btn));
    let (default_model_chosen, _) = shell.wait(SETTLE, |d| {
        d["shell"]["controls"]["model"]["active"]
            .as_str()
            .is_some_and(|m| m == "claude:default" || m == "claude:opus")
    });
    assert!(
        default_model_chosen,
        "picked flagless Default model by hand"
    );
    assert!(shell.click("composer:input"));
    shell.type_text("Run with default model");
    assert!(shell.click("composer:send"));
    let (def_started, d_def_run) = shell.wait(SETTLE, |d| {
        !d["session"].is_null()
            && d["session"]["rows"]
                .as_array()
                .is_some_and(|r| !r.is_empty())
    });
    assert!(def_started, "default-model override chat started");
    let def_session_id = d_def_run["session"]["id"]
        .as_str()
        .expect("default-model session id")
        .to_string();
    let (def_turn_seen, _) = shell.wait(SETTLE, |_| {
        goal_stub::stdin(&sandbox, &def_session_id)
            .iter()
            .any(|v| v.to_string().contains("Run with default model"))
    });
    assert!(def_turn_seen, "default-model turn reached stub");
    let def_argv = goal_stub::launches(&sandbox, &def_session_id);
    let default_model_overrode_agent =
        !def_argv.is_empty() && def_argv.iter().all(|l| !l.contains("--model"));
    assert!(
        default_model_overrode_agent,
        "picking Default overrides agent's sonnet model and omits --model flag: {def_argv:?}"
    );
    assert!(shell.click("composer:clear"));
    let (clear_dlg2, _) = shell.wait(SETTLE, |d| painted(d, "clear-context-confirm"));
    assert!(
        clear_dlg2,
        "clear context dialog opened after default-model check"
    );
    assert!(shell.click("clear-context-confirm"));
    let (cleared_after_def, _) = shell.wait(SETTLE, |d| {
        d["session"].is_null() && painted(d, "composer:input")
    });
    assert!(cleared_after_def, "cleared tab after default-model check");

    let default_key = io.handle().block_on(async {
        let current = j
            .call(&client, Request::GetAppSettings {})
            .await
            .expect("get_app_settings");
        let mut settings: AppSettings = serde_json::from_value(current).expect("decode settings");
        let agents_val = j
            .call(
                &client,
                Request::ListAgentFiles {
                    project_path: Some(project.clone()),
                },
            )
            .await
            .expect("list_agent_files");
        let agents: Vec<hyprlayer_core::agents::AgentFile> =
            serde_json::from_value(agents_val).expect("decode agents");
        let rev = agents
            .iter()
            .find(|a| a.name == "plan-reviewer")
            .expect("find plan-reviewer");
        let key = overlay_key(rev, Some(Path::new(&project)));
        settings.agents.default_agent = Some(key.clone());
        j.call(&client, Request::SetAppSettings { settings })
            .await
            .expect("set default agent");
        key
    });
    assert!(!default_key.is_empty());
    shell.chord("tab.new");
    let (default_filled, d) = shell.wait(SETTLE, |d| {
        chip_names(d) == vec!["plan-reviewer".to_string()]
    });
    assert!(
        default_filled,
        "default agent prefills fresh ordinary chat tab: {}",
        composer(&d)
    );
    let default_chip_id = format!("composer:agent-chip:{default_key}");
    assert!(shell.click(&default_chip_id));
    let (default_removed, _) = shell.wait(SETTLE, |d| chip_names(d).is_empty());
    assert!(default_removed, "removing default agent clears chip");
    let mut shell = shell.relaunch(&io, &sandbox);
    let (reopened_conn, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == "connected" && painted(d, &project_row)
    });
    assert!(reopened_conn, "reconnected after dismissing default agent");
    assert!(shell.click(&project_row));
    let (relisted2, _) = shell.wait(SETTLE, |d| painted(d, &ws_wt_row));
    assert!(relisted2, "workstream listed after dismiss relaunch");
    assert!(shell.click(&ws_wt_row));
    let (stayed_gone, d) = shell.wait(SETTLE, |d| painted(d, "composer:input"));
    assert!(stayed_gone, "reopened after dismissing default agent");
    shell.next_frames(8);
    let after_reopen = shell.dump();
    let default_stayed_dismissed = chip_names(&after_reopen).is_empty();
    assert!(
        default_stayed_dismissed,
        "dismissed default agent stays gone after restart: {}",
        composer(&after_reopen)
    );
    let _ = d;

    assert!(shell.click("composer:attach"));
    let (attach2, _) = shell.wait(SETTLE, |d| painted(d, "composer:attach:agent"));
    assert!(attach2, "+ menu opens for edit-agents check");
    assert!(shell.click("composer:attach:agent"));
    let (edit_btn, _) = shell.wait(SETTLE, |d| painted(d, "composer:menu:edit-agents"));
    assert!(edit_btn, "EDIT AGENTS painted in @ header");
    assert!(shell.click("composer:menu:edit-agents"));
    let (workshop_open, _) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == "workshop" && painted(d, "workshop")
    });
    assert!(workshop_open, "EDIT AGENTS opens Workshop");

    let proxy = shell.quit().expect("proxy for older server check");
    proxy.hide_features(&["chat_agent"]);
    let mut old_shell = Shell::open_again(&io, &sandbox, Some(proxy));
    let (old_conn, _) = old_shell.wait(SETTLE, |d| {
        d["connection"]["state"] == "connected" && painted(d, &project_row)
    });
    assert!(old_conn, "older server connected");
    assert!(old_shell.click(&project_row));
    let (old_ws, _) = old_shell.wait(SETTLE, |d| painted(d, &ws_wt_row));
    assert!(old_ws, "older server workstream listed");
    assert!(old_shell.click(&ws_wt_row));
    let (old_comp, _) = old_shell.wait(SETTLE, |d| painted(d, "composer:input"));
    assert!(old_comp, "older server composer painted");
    old_shell.chord("tab.new");
    old_shell.next_frames(8);
    let old_no_default = chip_names(&old_shell.dump()).is_empty();
    assert!(old_no_default, "older server never prefills default agent");
    assert!(old_shell.click("composer:attach"));
    let (old_attach, d_old_attach) =
        old_shell.wait(SETTLE, |d| painted(d, "composer:attach:files"));
    assert!(old_attach, "older server + menu opened");
    let old_no_add_agent = !painted(&d_old_attach, "composer:attach:agent");
    assert!(old_no_add_agent, "older server hides Add agent in + menu");
    old_shell.key("escape");
    old_shell.type_text("@");
    let (old_at, d_old_at) = old_shell.wait(SETTLE, |d| {
        menu_rows(d).iter().any(|r| r.contains("README.md"))
    });
    assert!(old_at, "older server @ menu lists files");
    let old_no_agents_in_at = !painted(&d_old_at, "composer:menu:edit-agents")
        && !menu_rows(&d_old_at).iter().any(|r| r == "@plan-reviewer");
    assert!(
        old_no_agents_in_at,
        "older server lists no agents in @ menu: {:?}",
        menu_rows(&d_old_at)
    );
    old_shell.quit();

    j.step("chat agent");
    j.guard(
        "chat agent picker, inline tokens, draft persistence, blocks, running bar/transcript, default agent, helper mentions, goal strip, rewind/clear, and older server gate work end-to-end",
        agents_above_files
            && draft_hidden
            && broken_listed
            && picked
            && replaced
            && shifted
            && f32::from(long_bounds.size.width) <= 181.0
            && removed_bs
            && broken_blocked
            && guarded_blocked
            && goal_stripped
            && restored
            && bypass_blocked
            && bypass_unblocked
            && started
            && bar_and_transcript
            && tip_has_name
            && no_mention_on_start
            && launched_from_flags
            && running_filtered
            && helper_sent
            && helper_chip_painted
            && helper_copy_raw
            && queued_chip_painted
            && handed_back_chip
            && handed_back_plain
            && opened_in_workshop
            && missing_toast
            && rewound_first
            && plain_after_rewind
            && cleared_clean
            && collision_disambiguated
            && col_tip_ok
            && uniq_tip_ok
            && default_model_overrode_agent
            && default_filled
            && default_stayed_dismissed
            && workshop_open
            && old_no_default
            && old_no_add_agent
            && old_no_agents_in_at,
        json!({
            "agents_above_files": agents_above_files,
            "draft_hidden": draft_hidden,
            "broken_listed": broken_listed,
            "picked": picked,
            "replaced_kept_override": replaced,
            "utf8_shifted": shifted,
            "long_capped": f32::from(long_bounds.size.width) <= 181.0,
            "removed_by_backspace": removed_bs,
            "paste_inert": true,
            "broken_blocked": broken_blocked,
            "guarded_blocked": guarded_blocked,
            "goal_stripped": goal_stripped,
            "restored_after_restart": restored,
            "bypass_blocked_on_main": bypass_blocked,
            "bypass_unblocked_by_pick": bypass_unblocked,
            "started_without_mention": started && no_mention_on_start,
            "bar_and_transcript": bar_and_transcript,
            "tip_has_name": tip_has_name,
            "launched_from_flags": launched_from_flags,
            "running_filtered": running_filtered,
            "helper_mention_sent": helper_sent,
            "helper_chip_painted": helper_chip_painted,
            "helper_copy_raw": helper_copy_raw,
            "queued_chip_painted": queued_chip_painted,
            "handed_back_chip": handed_back_chip,
            "handed_back_plain": handed_back_plain,
            "opened_in_workshop": opened_in_workshop,
            "missing_toast": missing_toast,
            "rewound_first": rewound_first,
            "plain_after_rewind": plain_after_rewind,
            "cleared_clean": cleared_clean,
            "collision_disambiguated": collision_disambiguated,
            "collision_tip_ok": col_tip_ok && uniq_tip_ok,
            "default_model_overrode_agent": default_model_overrode_agent,
            "default_filled": default_filled,
            "default_stayed_dismissed": default_stayed_dismissed,
            "workshop_open": workshop_open,
            "old_server_gated": old_no_default && old_no_add_agent && old_no_agents_in_at,
        }),
    );
    drop(server);
    j.finish();
}
