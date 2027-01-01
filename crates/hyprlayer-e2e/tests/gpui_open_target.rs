use std::path::PathBuf;
use std::time::Duration;

use hyprlayer_client::hosts::{Host, HostsFile, save as save_hosts};
use hyprlayer_client::ssh::{SshPrompt, SshPromptKind};
use hyprlayer_core::models::{WatchClickTarget, WatchTargetKind};
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_desktop::config::{Config, Launch};
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::{Route, SettingsSection};
use hyprlayer_desktop::notify::{self, MAX_OPEN_TARGET_BYTES, parse_open_target};
use hyprlayer_desktop::omarchy_bar::OmarchyBarConfig;
use hyprlayer_desktop::relaunch;
use hyprlayer_desktop::single_instance::{self, Instance};
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Sandbox, Server, json, text};
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);

fn seed_repo(sandbox: &Sandbox, name: &str) -> PathBuf {
    let dir = sandbox.root.join("repos").join(name);
    std::fs::create_dir_all(&dir).expect("create repo dir");
    std::fs::write(dir.join("README.md"), "# open target test\n").expect("write README");
    let run = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(&dir)
            .env("GIT_AUTHOR_NAME", "E2E")
            .env("GIT_AUTHOR_EMAIL", "e2e@example.com")
            .env("GIT_COMMITTER_NAME", "E2E")
            .env("GIT_COMMITTER_EMAIL", "e2e@example.com")
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["init", "-b", "main"]);
    run(&["add", "."]);
    run(&["commit", "-m", "init"]);
    dir
}

fn encode_target(target: &WatchClickTarget) -> String {
    serde_json::to_string(target).expect("encode click target")
}

#[test]
fn gpui_open_target() {
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_open_target", &sandbox);
    j.step("strict --open argument validation");

    let valid_session_json = encode_target(&WatchClickTarget {
        server_id: "local".into(),
        project_path: Some("/tmp/my project with spaces".into()),
        workstream_id: Some("ws-1".into()),
        target: WatchTargetKind::Session {
            session_id: "sess-1".into(),
        },
    });
    let parsed_launch = Launch::parse(["--open".to_string(), valid_session_json]);
    let bad_unknown_kind = Launch::parse([
        "--open".to_string(),
        r#"{"serverId":"local","target":{"kind":"exec","cmd":"id"}}"#.to_string(),
    ]);
    let bad_extra_field = Launch::parse([
        "--open".to_string(),
        r#"{"serverId":"local","extra":1,"target":{"kind":"server"}}"#.to_string(),
    ]);
    let bad_oversized = Launch::parse([
        "--open".to_string(),
        format!(
            r#"{{"serverId":"local","target":{{"kind":"workstream","workstreamId":"{}"}}}}"#,
            "a".repeat(MAX_OPEN_TARGET_BYTES + 1)
        ),
    ]);
    let bad_control = Launch::parse([
        "--open".to_string(),
        "{\"serverId\":\"local\",\"target\":{\"kind\":\"workstream\",\"workstreamId\":\"ws\n1\"}}"
            .to_string(),
    ]);
    let bad_dash_server = Launch::parse([
        "--open".to_string(),
        r#"{"serverId":"-oProxyCommand=id","target":{"kind":"server"}}"#.to_string(),
    ]);
    j.guard(
        "strict_open_parser_accepts_valid_and_rejects_untrusted",
        parsed_launch.is_ok()
            && bad_unknown_kind.is_err()
            && bad_extra_field.is_err()
            && bad_oversized.is_err()
            && bad_control.is_err()
            && bad_dash_server.is_err(),
        json!({
            "valid": parsed_launch.is_ok(),
            "unknownKindRejected": bad_unknown_kind.is_err(),
            "extraFieldRejected": bad_extra_field.is_err(),
            "oversizedRejected": bad_oversized.is_err(),
            "controlRejected": bad_control.is_err(),
            "dashServerRejected": bad_dash_server.is_err(),
        }),
    );

    j.step("seed project, workstreams, queue, and chat session");
    let io = Io::start();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();

    let repo = seed_repo(&sandbox, "project with spaces");
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let ws1_val =
        io.handle()
            .block_on(create_workstream(&mut j, &client, &project, "First stream"));
    let ws1_id = text(&ws1_val, "/item/id");
    j.alias(&ws1_id, "$WS_1");
    let ws2_val = io.handle().block_on(create_workstream(
        &mut j,
        &client,
        &project,
        "Second stream",
    ));
    let ws2_id = text(&ws2_val, "/item/id");
    j.alias(&ws2_id, "$WS_2");

    let queue_item = io
        .handle()
        .block_on(client.add_lead_queue_item(
            project.clone(),
            "Queued task".into(),
            "Queued summary".into(),
        ))
        .expect("add_lead_queue_item");

    let session_id = io.handle().block_on(async {
        let (session, _, _, mut events) = client
            .start_stage_session_stream(
                ws1_id.clone(),
                Stage::General,
                "first prompt".into(),
                vec![],
                StreamStartOpts {
                    harness: Some(Harness::Claude),
                    ..Default::default()
                },
            )
            .await
            .expect("start_stage_session_stream");
        let sid = session.id.clone();
        client
            .launch_and_converse(sid.clone())
            .await
            .expect("launch_and_converse");
        let deadline = tokio::time::Instant::now() + SETTLE;
        loop {
            let next = tokio::time::timeout_at(deadline, events.recv())
                .await
                .expect("wait for first turn")
                .expect("session event");
            if matches!(next, SessionEvent::TurnDone { .. }) {
                break;
            }
        }
        for i in 0..6 {
            client
                .send_desktop_message(
                    sid.clone(),
                    format!("follow up message number {i} to make transcript scroll"),
                    vec![],
                    None,
                    None,
                    None,
                )
                .await
                .expect("send_desktop_message");
            let deadline = tokio::time::Instant::now() + SETTLE;
            loop {
                let next = tokio::time::timeout_at(deadline, events.recv())
                    .await
                    .expect("wait for follow-up turn")
                    .expect("session event");
                if matches!(next, SessionEvent::TurnDone { .. }) {
                    break;
                }
            }
        }
        sid
    });
    j.alias(&session_id, "$SESSION_1");

    let closed_target_json = encode_target(&WatchClickTarget {
        server_id: "local".into(),
        project_path: Some(project.clone()),
        workstream_id: Some(ws1_id.clone()),
        target: WatchTargetKind::Session {
            session_id: session_id.clone(),
        },
    });
    let closed_target = parse_open_target(&closed_target_json).expect("valid closed target");

    j.step("closed app starts at exact chat target");
    notify::click(closed_target.clone());

    let mut shell = Shell::open_as(&io, &sandbox, "open-target", |c| Config {
        omarchy_bar: OmarchyBarConfig::DevBuild,
        ..c
    });

    let (closed_opened, d_closed) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("workstream")
            && d["shell"]["route"]["workstream"] == json!(ws1_id)
            && d["session"]["id"] == json!(session_id)
            && d["session"]["painted"] == json!(true)
            && d["session"]["following"] == json!(true)
    });
    j.guard(
        "closed_app_starts_at_exact_chat_newest_message",
        closed_opened,
        json!({
            "page": d_closed["shell"]["route"]["page"],
            "matchesWs1": d_closed["shell"]["route"]["workstream"] == json!(ws1_id),
            "matchesSession": d_closed["session"]["id"] == json!(session_id),
            "painted": d_closed["session"]["painted"],
            "following": d_closed["session"]["following"],
        }),
    );

    j.step("open app handles targets over single-instance socket");
    let inst_data = sandbox.root.join("single-instance-data");
    std::fs::create_dir_all(&inst_data).expect("create single instance dir");
    let guard = match single_instance::acquire(&inst_data, None).expect("acquire first lock") {
        Instance::First(guard) => guard,
        Instance::Second => panic!("expected first instance lock"),
    };
    let _focus_rx = guard.serve(&io);

    let scrolled_up = {
        let b = shell.bounds_of("transcript").expect("transcript bounds");
        let center = json!({
            "x": f32::from(b.origin.x + b.size.width * 0.5),
            "y": f32::from(b.origin.y + b.size.height * 0.5),
        });
        let _ = shell.ask(json!({ "op": "scroll", "from": center, "lines": 20.0 }));
        shell
            .wait(Duration::from_secs(5), |d| {
                d["session"]["following"] == json!(false)
            })
            .0
    };
    let _ = single_instance::acquire(&inst_data, Some(&closed_target));
    let (jumped_to_newest, d_jumped) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == json!(session_id) && d["session"]["following"] == json!(true)
    });
    j.guard(
        "scrolled_up_chat_jumps_back_to_newest_message",
        scrolled_up && jumped_to_newest,
        json!({
            "scrolledUp": scrolled_up,
            "followingAfterOpen": d_jumped["session"]["following"],
        }),
    );

    let closed_tabs = shell.close_tabs_but("none");
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    let (at_home, _) = shell.wait(SETTLE, |d| d["shell"]["route"]["page"] == json!("home"));

    let second = single_instance::acquire(&inst_data, Some(&closed_target))
        .expect("forward open target to open app");
    let (reopened_closed_tab, d_reopened) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("workstream")
            && d["shell"]["route"]["workstream"] == json!(ws1_id)
            && d["session"]["id"] == json!(session_id)
            && d["session"]["painted"] == json!(true)
            && d["session"]["following"] == json!(true)
    });
    j.guard(
        "open_app_reopens_closed_tab_from_single_instance_socket",
        closed_tabs && at_home && matches!(second, Instance::Second) && reopened_closed_tab,
        json!({
            "closedTabs": closed_tabs,
            "atHome": at_home,
            "forwarded": matches!(second, Instance::Second),
            "page": d_reopened["shell"]["route"]["page"],
            "matchesWs1": d_reopened["shell"]["route"]["workstream"] == json!(ws1_id),
            "matchesSession": d_reopened["session"]["id"] == json!(session_id),
            "following": d_reopened["session"]["following"],
        }),
    );

    let ws2_target = parse_open_target(&encode_target(&WatchClickTarget {
        server_id: "local".into(),
        project_path: Some(project.clone()),
        workstream_id: Some(ws2_id.clone()),
        target: WatchTargetKind::Workstream {
            workstream_id: ws2_id.clone(),
        },
    }))
    .expect("valid ws2 target");
    let _ = single_instance::acquire(&inst_data, Some(&ws2_target));
    let (opened_ws2, d_ws2) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("workstream")
            && d["shell"]["route"]["workstream"] == json!(ws2_id)
    });
    j.guard(
        "open_app_switches_to_workstream_target",
        opened_ws2,
        json!({
            "page": d_ws2["shell"]["route"]["page"],
            "matchesWs2": d_ws2["shell"]["route"]["workstream"] == json!(ws2_id),
        }),
    );

    let queue_target = parse_open_target(&encode_target(&WatchClickTarget {
        server_id: "local".into(),
        project_path: Some(project.clone()),
        workstream_id: None,
        target: WatchTargetKind::Queue {
            project_path: project.clone(),
            queue_item_id: Some(queue_item.id.clone()),
            workstream_id: None,
        },
    }))
    .expect("valid queue target");
    let _ = single_instance::acquire(&inst_data, Some(&queue_target));
    let (opened_queue, d_queue) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("board")
            && d["shell"]["route"]["project"] == json!(project)
    });
    j.guard(
        "open_app_opens_queue_target",
        opened_queue,
        json!({
            "page": d_queue["shell"]["route"]["page"],
            "matchesProject": d_queue["shell"]["route"]["project"] == json!(project),
        }),
    );

    let mq_target = parse_open_target(&encode_target(&WatchClickTarget {
        server_id: "local".into(),
        project_path: Some(project.clone()),
        workstream_id: Some(ws1_id.clone()),
        target: WatchTargetKind::MergeQueue {
            project_path: project.clone(),
        },
    }))
    .expect("valid merge queue target");
    let _ = single_instance::acquire(&inst_data, Some(&mq_target));
    let (opened_mq, d_mq) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("board")
            && d["shell"]["route"]["project"] == json!(project)
    });
    j.guard(
        "open_app_opens_merge_queue_target",
        opened_mq,
        json!({
            "page": d_mq["shell"]["route"]["page"],
            "matchesProject": d_mq["shell"]["route"]["project"] == json!(project),
        }),
    );

    j.step("vanished targets fall back cleanly without error dialogs");
    let vanished_session = parse_open_target(&encode_target(&WatchClickTarget {
        server_id: "local".into(),
        project_path: Some(project.clone()),
        workstream_id: Some(ws1_id.clone()),
        target: WatchTargetKind::Session {
            session_id: "sess-does-not-exist".into(),
        },
    }))
    .expect("valid vanished session target");
    let _ = single_instance::acquire(&inst_data, Some(&vanished_session));
    let (fell_back_to_ws, d_fb_ws) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("workstream")
            && d["shell"]["route"]["workstream"] == json!(ws1_id)
    });

    let vanished_ws = parse_open_target(&encode_target(&WatchClickTarget {
        server_id: "local".into(),
        project_path: Some(project.clone()),
        workstream_id: Some("ws-does-not-exist".into()),
        target: WatchTargetKind::Workstream {
            workstream_id: "ws-does-not-exist".into(),
        },
    }))
    .expect("valid vanished ws target");
    let _ = single_instance::acquire(&inst_data, Some(&vanished_ws));
    let (fell_back_to_project, d_fb_proj) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("board")
            && d["shell"]["route"]["project"] == json!(project)
    });
    j.guard(
        "vanished_targets_fall_back_without_error_dialog",
        fell_back_to_ws
            && fell_back_to_project
            && d_fb_ws["shell"]["toast"].is_null()
            && d_fb_proj["shell"]["toast"].is_null(),
        json!({
            "wsFallbackPage": d_fb_ws["shell"]["route"]["page"],
            "projectFallbackPage": d_fb_proj["shell"]["route"]["page"],
        }),
    );

    j.step("Appearance tab shows dev-build Omarchy bar switch");
    shell.nav(|n, _, cx| n.open_settings(SettingsSection::Appearance, None, cx));
    let (dev_switch_shown, d_dev_settings) = shell.wait(SETTLE, |d| {
        painted(d, "settings:omarchy-bar")
            && d["shell"]["settings"]["page"]["omarchyBar"]["visible"] == json!(true)
    });
    let dev_bar = &d_dev_settings["shell"]["settings"]["page"]["omarchyBar"];
    j.guard(
        "dev_build_shows_disabled_omarchy_bar_switch_with_note",
        dev_switch_shown
            && dev_bar["canToggle"] == json!(false)
            && dev_bar["note"].as_str().is_some_and(|s| !s.is_empty()),
        json!({ "omarchyBar": dev_bar }),
    );

    j.step("notification vs bar targets while disconnected, user nav, timeout, and sign-in pause");
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    let _ = shell.wait(SETTLE, |d| d["shell"]["route"]["page"] == json!("home"));

    drop(server);
    let (disconnected, _) = shell.wait(SETTLE, |d| d["connection"]["state"] != json!("connected"));

    notify::click(notify::Target {
        server_id: None,
        project_path: None,
        workstream_id: ws2_id.clone(),
        about: notify::About::Workstream,
        ask: None,
    });
    let (notif_moved_immediately, d_notif) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("workstream")
            && d["shell"]["route"]["workstream"] == json!(ws2_id)
    });
    j.guard(
        "notification_click_navigates_immediately_while_disconnected",
        disconnected
            && notif_moved_immediately
            && d_notif["connection"]["state"] != json!("connected"),
        json!({
            "disconnected": disconnected,
            "movedImmediately": notif_moved_immediately,
            "connectionState": d_notif["connection"]["state"],
        }),
    );

    let bar_ws1 = parse_open_target(&encode_target(&WatchClickTarget {
        server_id: "local".into(),
        project_path: Some(project.clone()),
        workstream_id: Some(ws1_id.clone()),
        target: WatchTargetKind::Workstream {
            workstream_id: ws1_id.clone(),
        },
    }))
    .expect("valid bar ws1 target");
    notify::click(bar_ws1.clone());
    let _ = shell.wait(Duration::from_millis(150), |d| {
        d["shell"]["route"]["workstream"] == json!(ws1_id)
    });
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    let _ = shell.wait(SETTLE, |d| d["shell"]["route"]["page"] == json!("home"));

    let server2 = io.handle().block_on(Server::start(&sandbox));
    let (reconnected_after_nav, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected")
            && !d["lists"]["workstreams"]
                .as_array()
                .is_none_or(Vec::is_empty)
    });
    let (yanked_after_nav, d_after_nav) = shell.wait(Duration::from_millis(400), |d| {
        d["shell"]["route"]["workstream"] == json!(ws1_id)
    });
    j.guard(
        "bar_target_dropped_when_user_navigates_away",
        reconnected_after_nav
            && !yanked_after_nav
            && d_after_nav["shell"]["route"]["page"] == json!("home"),
        json!({
            "reconnected": reconnected_after_nav,
            "page": d_after_nav["shell"]["route"]["page"],
        }),
    );

    drop(server2);
    let _ = shell.wait(SETTLE, |d| d["connection"]["state"] != json!("connected"));
    shell.nav(|n, _, _| n.bar_target_wait_limit = Duration::from_millis(600));
    notify::click(bar_ws1.clone());
    let _ = shell.wait(Duration::from_millis(800), |_| false);
    let server3 = io.handle().block_on(Server::start(&sandbox));
    let (reconnected_after_expire, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected")
            && !d["lists"]["workstreams"]
                .as_array()
                .is_none_or(Vec::is_empty)
    });
    let (yanked_after_expire, d_after_expire) = shell.wait(Duration::from_millis(400), |d| {
        d["shell"]["route"]["workstream"] == json!(ws1_id)
    });
    j.guard(
        "bar_target_expires_after_wait_limit",
        reconnected_after_expire
            && !yanked_after_expire
            && d_after_expire["shell"]["route"]["page"] == json!("home"),
        json!({
            "reconnected": reconnected_after_expire,
            "page": d_after_expire["shell"]["route"]["page"],
        }),
    );

    drop(server3);
    let _ = shell.wait(SETTLE, |d| d["connection"]["state"] != json!("connected"));
    shell.nav(|n, _, cx| {
        n.hosts.update(cx, |h, cx| {
            h.prompts.push(SshPrompt {
                id: "signin-1".into(),
                host: Host {
                    destination: "staging".into(),
                    label: "Staging".into(),
                },
                kind: SshPromptKind::Secret,
                message: "Password:".into(),
                key_type: None,
                fingerprint: None,
                key_host: None,
                retry: false,
            });
            cx.notify();
        });
    });
    notify::click(bar_ws1);
    notify::click(ws2_target);
    let _ = shell.wait(Duration::from_millis(800), |_| false);
    let _server4 = io.handle().block_on(Server::start(&sandbox));
    shell.nav(|n, _, cx| {
        n.hosts.update(cx, |h, cx| {
            h.prompts.clear();
            cx.notify();
        });
    });
    let (opened_after_signin, d_after_signin) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected")
            && d["shell"]["route"]["page"] == json!("workstream")
            && d["shell"]["route"]["workstream"] == json!(ws2_id)
    });
    j.guard(
        "bar_target_pauses_during_sign_in_and_newer_click_wins",
        opened_after_signin,
        json!({
            "page": d_after_signin["shell"]["route"]["page"],
            "matchesWs2": d_after_signin["shell"]["route"]["workstream"] == json!(ws2_id),
        }),
    );

    j.step("different server switches hosts.json and relaunches with --open");
    let remote_host = Host {
        destination: "remote-box".into(),
        label: "Remote Box".into(),
    };
    save_hosts(
        &shell.config_dir,
        &HostsFile {
            hosts: vec![remote_host],
            active: None,
            local_profile: None,
        },
    )
    .expect("save hosts.json");
    let remote_target_json = encode_target(&WatchClickTarget {
        server_id: "remote-box".into(),
        project_path: None,
        workstream_id: None,
        target: WatchTargetKind::Server,
    });
    let remote_target = parse_open_target(&remote_target_json).expect("valid remote target");
    let _ = single_instance::acquire(&inst_data, Some(&remote_target));
    let (relaunch_seen, _) =
        shell.wait(SETTLE, |d| d["hosts"]["model"]["relaunched"] == json!(true));
    let relaunched_open = shell.cx.read(relaunch::requested_open);
    let saved_hosts = hyprlayer_client::hosts::load(&shell.config_dir);
    j.guard(
        "other_server_switches_hosts_json_and_relaunches_with_open_arg",
        relaunch_seen
            && saved_hosts.active.as_deref() == Some("remote-box")
            && relaunched_open.as_deref() == Some(remote_target_json.as_str()),
        json!({
            "relaunchSeen": relaunch_seen,
            "activeHost": saved_hosts.active,
            "relaunchedOpen": relaunched_open,
        }),
    );

    j.finish();
}
