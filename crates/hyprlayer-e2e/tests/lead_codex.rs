//! The Lead on codex: it launches under a guarded read-only sandbox, takes over the claude Lead's
//! agents, worktrees and conversation, edits and commits only where it owns, shares claude's
//! project memory, and hands everything back. A hook codex won't trust refuses the launch.
//!
//! claude is `goal_stub`'s stand-in, codex `codex_lead_stub`'s.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use hyprlayer_core::models::AgentControlLevel;
use hyprlayer_core::{Harness, SessionEvent};
use hyprlayer_e2e::agent_stub::{
    McpDriver, agent_env, env_var, lines, set_level, tool_failed, tool_text,
};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::symlinks::symlink;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value};
use hyprlayer_e2e::{codex_lead_stub, eventually, goal_stub, json, text};
use hyprlayer_server::client::RpcClient;
use tokio::io::AsyncWriteExt;

const IO: Duration = Duration::from_secs(30);

const MEMORY: &str = "---\nname: Release\ndescription: how releases ship\nmetadata:\n  type: project\n---\nTag it.\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lead_codex() {
    let real_config = real_config_digest();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    let codex_home = sandbox.home.join(".codex");
    std::fs::create_dir_all(codex_home.join("rules")).expect("the user's codex home");
    std::fs::write(codex_home.join("auth.json"), "{}").expect("auth.json");
    std::fs::write(codex_home.join("rules/default.rules"), "").expect("a user rule");
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("lead_codex", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    let main_head = sandbox.git(&repo, &["rev-parse", "HEAD"]);

    j.step("the claude Lead saves a memory, starts an agent and keeps a worktree");
    let claude = message_lead(&mut j, &c, &project, "E2E_LEAD")
        .await
        .expect("a claude Lead");
    j.alias(&claude, "$CLAUDE_LEAD");
    turns_done(&c, &claude, 1).await;
    let mut mcp = lead_mcp(&mut j, &sandbox, &claude, "$CLAUDE_TOKEN").await;
    let saved = outcome(
        &mcp.call(
            "lead_memory",
            json!({ "operation": "write", "name": "release.md", "content": MEMORY }),
        )
        .await,
    );
    let delegated = create(&mut mcp, "delegated").await;
    let spawned = mcp
        .call(
            "spawn_agent",
            json!({ "prompt": "E2E_CHILD", "title": "child", "harness": "claude", "workstream_id": delegated.0 }),
        )
        .await;
    let child = text(&parsed(&spawned), "/sessionId");
    j.alias(&child, "$CHILD");
    turns_done(&c, &child, 1).await;
    let owned = create(&mut mcp, "owned").await;
    j.guard(
        "its memory is saved, its agent starts and it keeps a worktree",
        saved == "ok" && outcome(&spawned) == "ok" && owned.1.is_dir(),
        json!({ "memory": saved, "spawn": outcome(&spawned) }),
    );
    drop(mcp);

    j.step("the project's Lead moves to codex");
    set_harness(&mut j, &c, &project, Harness::Codex).await;
    let mut settings = c.get_app_settings().await.expect("settings");
    let mut lead = settings.agent_control.lead();
    lead.set_model_settings(
        Harness::Codex,
        hyprlayer_core::settings::LeadModelSettings {
            model: Some("gpt-6.2-sol".into()),
            effort: Some("high".into()),
        },
    );
    settings.agent_control.lead = Some(lead);
    c.set_app_settings(settings)
        .await
        .expect("save Codex Lead model");
    let codex = c
        .send_chat_message(
            claude.clone(),
            "E2E_SWITCH".into(),
            vec![],
            None,
            Some("lead-chat-handoff".into()),
            None,
        )
        .await
        .expect("send from the Claude Lead chat")
        .expect("successor receipt");
    assert_ne!(codex, claude);
    j.alias(&codex, "$CODEX_LEAD");
    turns_done(&c, &codex, 1).await;
    for (id, expected) in [(&claude, 0), (&codex, 1)] {
        let log = c
            .get_session_log(id.clone())
            .await
            .expect("handoff transcript");
        assert_eq!(log.iter().filter(|item| matches!(&item.event,
            SessionEvent::UserMessage { client_message_id: Some(id), .. } if id == "lead-chat-handoff"
        )).count(), expected);
    }
    let counted: Vec<u32> = c
        .get_session_log(codex.clone())
        .await
        .expect("codex transcript")
        .iter()
        .filter_map(|item| match item.event {
            SessionEvent::Usage { context_tokens, .. } => Some(context_tokens),
            _ => None,
        })
        .collect();
    j.guard(
        "a codex chat's context counts the last call's reply as well as its input",
        counted == [23_630],
        json!({ "contextTokens": counted }),
    );
    let launch = launches(&sandbox, &codex).pop().unwrap_or_default();
    let argv = strings(&launch["argv"]);
    let has = |part: &str| argv.iter().any(|arg| arg.contains(part));
    let thread = request(&sandbox, &codex, "thread/start");
    assert_eq!(thread["params"]["model"], "gpt-6.2-sol");
    let first_turn = request(&sandbox, &codex, "turn/start");
    assert_eq!(first_turn["params"]["effort"], "high");
    let posture = json!({
        "profile": has("default_permissions='hyprlayer-lead'"),
        "rootReadOnly": has("\":root\" = \"read\""),
        "network": has("permissions.hyprlayer-lead.network.enabled=true"),
        "projectUntrusted": has("trust_level='untrusted'"),
        "turnEndCompaction": has("model_post_turn_compact_threshold_percent=85"),
        "approvalPolicy": thread["params"]["approvalPolicy"],
        "sandboxParam": thread["params"].get("sandbox").is_some(),
        "hookTrust": thread["params"]["config"]["hooks.state"],
        "ownHome": launch["codexHome"] != json!(codex_home.display().to_string()),
        "home": launch["home"],
        "opensOwned": has(&owned.1.display().to_string()),
        "opensDelegated": has(&delegated.1.display().to_string()),
    });
    j.guard(
        "codex starts read-only with network and no approvals, trusting only the guard's hash, on its own home holding just the sign-in, writing the owned worktree and not the delegated one",
        posture["profile"] == json!(true)
            && posture["rootReadOnly"] == json!(true)
            && posture["network"] == json!(true)
            && posture["projectUntrusted"] == json!(true)
            && posture["approvalPolicy"] == json!("never")
            && posture["sandboxParam"] == json!(false)
            && posture["home"] == json!([{ "name": "auth.json", "link": true }])
            && posture["ownHome"] == json!(true)
            && posture["opensOwned"] == json!(true)
            && posture["opensDelegated"] == json!(false),
        posture.clone(),
    );
    let instructions = text(&thread, "/params/developerInstructions");
    let opening = first_message(&c, &codex).await;
    let handed = json!({
        "prompt": instructions.contains("You are the Lead Engineer"),
        "memoryIndex": instructions.contains("(release.md) — how releases ship"),
        "background": opening.contains("Background from the claude Lead"),
        "askedBefore": opening.contains("Asked: E2E_LEAD"),
        "claudeStopped": !live(&c, &claude).await,
    });
    j.guard(
        "it carries the Lead's prompt and claude's memory index, opens on its predecessor's conversation, and the claude Lead is stopped",
        all_true(&handed),
        handed.clone(),
    );

    j.step("the codex Lead's guard refuses the main checkout");
    let guard = guard_command(&argv);
    let env = in_sandbox_home(agent_env(&sandbox, &codex), &sandbox);
    let readme = repo.join("README.md");
    let patch = format!(
        "*** Begin Patch\n*** Update File: {}\n@@\n-# demo\n+# no\n*** End Patch\n",
        readme.display()
    );
    let mine = format!(
        "*** Begin Patch\n*** Add File: {}\n+mine\n*** End Patch\n",
        owned.1.join("mine.txt").display()
    );
    let verdicts = json!({
        "shellWrite": hook(&guard, &env, &repo, "Bash", &format!("echo no > {}", readme.display())).await,
        "patch": hook(&guard, &env, &repo, "apply_patch", &patch).await,
        "commit": hook(&guard, &env, &repo, "Bash", "git commit -am no").await,
        "ownPatch": hook(&guard, &env, &repo, "apply_patch", &mine).await,
        "read": hook(&guard, &env, &repo, "Bash", match cfg!(windows) {
            true => "git log --oneline | Select-Object -First 3",
            false => "git log --oneline | head -3",
        }).await,
    });
    j.guard(
        "a shell write, a patch and a commit there are denied; a patch in its own worktree and a read pass",
        verdicts
            == json!({ "shellWrite": "deny", "patch": "deny", "commit": "deny", "ownPatch": "allow", "read": "allow" }),
        verdicts.clone(),
    );
    let planted = owned.1.join("planted");
    for dir in ["objects", "refs/heads"] {
        std::fs::create_dir_all(planted.join(dir)).expect("a planted repo");
    }
    std::fs::write(planted.join("HEAD"), "ref: refs/heads/x\n").expect("a planted HEAD");
    std::fs::write(
        planted.join("config"),
        format!("[core]\n\tbare = false\n\tworktree = {}\n", repo.display()).replace('\\', "/"),
    )
    .expect("a planted config");
    let mut shell_verdicts = serde_json::Map::new();
    for (name, cwd, command) in shell_forms(&repo, &readme, &owned.1, &sandbox.home) {
        shell_verdicts.insert(
            name.into(),
            hook(&guard, &env, cwd, "Bash", &command).await.into(),
        );
    }
    let shell_verdicts = Value::Object(shell_verdicts);
    j.guard(
        "the Lead's own shell (PowerShell on Windows) is refused every write form into the main checkout and every git write but a plain fetch, and still reads and writes its own worktree",
        shell_verdicts
            == json!({
                "redirectAll": "deny", "appendErrors": "deny", "outFile": "deny", "setContent": "deny",
                "remove": "deny", "moveOut": "deny", "cmd": "deny", "locatedThere": "deny",
                "api": "deny", "unresolvable": "deny", "wildcard": "deny", "inBlock": "deny",
                "verbatim": "deny", "archive": "deny", "gitOutside": "deny", "mergeFile": "deny",
                "cargoTarget": "deny", "ownCommit": "deny", "rebaseExec": "deny",
                "fetchRefspec": "deny", "plantedRepo": "deny", "fetch": "allow",
                "globalConfig": "deny",
                "readPipeline": "allow", "stashList": "allow", "ownWrite": "allow", "ownAppend": "allow",
            }),
        shell_verdicts.clone(),
    );
    let branch = sandbox.git(&owned.1, &["branch", "--show-current"]);
    let config_verdicts = config_forms(
        &mut j,
        &guard,
        &env,
        (&repo, &owned.1, &sandbox.home),
        branch.trim(),
    )
    .await;
    j.guard(
        "git is refused where config git would read, or a program it would run, is the Lead's to write; \
those files, the shell's profiles, ssh, gh, the agents' settings and hooks, git's credentials and the user's bin are refused as write targets, \
and every write while git's config can't be read; a planted git on PATH never runs, and git's config still names the files the Lead can't write; gh --version passes; a relative hooksPath is the worktree's to write; \
a push git would send to the upstream main is refused unless it names its destination, a push to a remote no push config remaps passes, and a fetch config maps into branches; plain fetches, of a remote or of refs into FETCH_HEAD, pass",
        config_verdicts
            == json!({
                "globalProgram": "deny", "includedConfig": "deny", "includeTarget": "deny",
                "shellProfile": "deny", "localBin": "deny", "ghVersion": "allow",
                "sshConfig": "deny", "ghConfig": "deny",
                "pushUpstream": "deny", "pushHeads": "deny", "pushNamed": "allow", "fetchIntoBranches": "deny",
                "fetchOrigin": "allow", "fetchQuiet": "allow", "fetchBranch": "allow", "fetchPull": "allow",
                "claudeSettings": "deny", "claudeHook": "deny", "codexConfig": "deny", "credentials": "deny",
                "pushOtherRemote": "allow", "relativeHooks": "deny", "unreadableConfig": "deny",
                "plantedGit": "deny", "plantedGitRan": false,
            }),
        config_verdicts.clone(),
    );
    executable_forms(&mut j, &guard, &env, &repo, &owned.1).await;
    own_git_forms(&mut j, &guard, &env, &repo, &owned.1).await;
    spelled_forms(&mut j, &guard, &env, &repo, &owned.1).await;
    started_forms(&mut j, &guard, &env, &repo, (&owned.1, branch.trim())).await;
    everyday_forms(&mut j, &guard, &env, &repo, &owned.1).await;
    mistaken_forms(&mut j, &guard, &env, &repo, (&owned.1, branch.trim())).await;
    relative_forms(&mut j, &guard, &env, &repo, (&owned.1, &delegated.1)).await;
    unowned_git_forms(&mut j, &guard, &env, &repo, &owned.1).await;
    shared_budget_forms(&mut j, &guard, &env, &repo, (&owned.1, &delegated.1)).await;

    j.step("it commits in the worktree it took over, and manages the agent it inherited");
    let mut mcp = lead_mcp(&mut j, &sandbox, &codex, "$CODEX_TOKEN").await;
    std::fs::write(owned.1.join("mine.txt"), "mine\n").expect("the Lead's edit");
    let committed = mcp
        .call(
            "commit_workstream",
            json!({ "workstream_id": owned.0, "message": "docs: mine\n\nCo-Authored-By: Codex <codex@openai.com>", "paths": ["mine.txt"] }),
        )
        .await;
    let commit = json!({
        "outcome": outcome(&committed),
        "message": sandbox.git(&owned.1, &["log", "-1", "--format=%B"]).trim(),
        "mainMoved": sandbox.git(&repo, &["rev-parse", "HEAD"]) != main_head,
    });
    j.guard(
        "the server commits there without the attribution trailer, and main does not move",
        commit == json!({ "outcome": "ok", "message": "docs: mine", "mainMoved": false }),
        commit.clone(),
    );
    let memory = parsed(
        &mcp.call(
            "lead_memory",
            json!({ "operation": "read", "name": "release.md" }),
        )
        .await,
    );
    let before_report = turn_count(&c, &codex).await;
    let messaged = mcp
        .call(
            "message_agent",
            json!({ "session_id": child, "message": "E2E_AGAIN" }),
        )
        .await;
    let reported = eventually_true(|| {
        requests(&sandbox, &codex)
            .iter()
            .any(|r| r["method"] == "turn/start" && r.to_string().contains(&child))
    })
    .await;
    turns_done(&c, &codex, before_report + 1).await;
    let inherited = json!({
        "memory": memory["content"] == json!(MEMORY),
        "message": outcome(&messaged) == "ok",
        "reportReachesCodex": reported,
        "claudeStillStopped": !live(&c, &claude).await,
    });
    j.guard(
        "it reads claude's memory, messages the inherited agent, and that agent's report reaches it without reviving the claude Lead",
        all_true(&inherited),
        inherited.clone(),
    );

    j.step("a worktree it creates opens on its next turn, and cannot be given away while open");
    let fresh = create(&mut mcp, "fresh").await;
    drop(mcp);
    let before = turn_count(&c, &codex).await;
    let before_token = token(&sandbox, &codex);
    let launches_before = launches(&sandbox, &codex).len();
    message_lead(&mut j, &c, &project, "E2E_NEXT")
        .await
        .expect("the next turn");
    turns_done(&c, &codex, before + 1).await;
    eventually(IO, || launches(&sandbox, &codex).len() > launches_before).await;
    let relaunched = launches(&sandbox, &codex).pop().unwrap_or_default();
    let mut mcp = lead_mcp_after(&mut j, &sandbox, &codex, "$CODEX_TOKEN_2", &before_token).await;
    let spawn = outcome(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_FRESH", "harness": "claude", "workstream_id": fresh.0 }),
        )
        .await,
    );
    let elsewhere = create(&mut mcp, "elsewhere").await;
    let working = outcome(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_ELSEWHERE", "harness": "claude", "workstream_id": elsewhere.0 }),
        )
        .await,
    );
    let reload = json!({
        "opensFresh": strings(&relaunched["argv"]).iter().any(|a| a.contains(&fresh.1.display().to_string())),
        "spawnWhileOpen": spawn.contains("until its next turn"),
        "spawnElsewhere": working,
    });
    j.guard(
        "the next turn's sandbox writes the new worktree, a spawn into it waits for another turn, and a spawn elsewhere works",
        reload == json!({ "opensFresh": true, "spawnWhileOpen": true, "spawnElsewhere": "ok" }),
        reload.clone(),
    );
    drop(mcp);

    j.step("a message still addressed to the replaced claude Lead reaches codex");
    // A desktop resumes the session it types into before it sends.
    let resumed_claude = c
        .resume_session_stream(claude.clone(), None, None, None, None)
        .await
        .expect("resume the replaced Lead");
    let before = turn_count(&c, &codex).await;
    let took = c
        .send_chat_message(
            claude.clone(),
            "E2E_LATE".into(),
            vec![],
            None,
            Some("lead-chat-late".into()),
            None,
        )
        .await
        .expect("send to the replaced Lead");
    turns_done(&c, &codex, before + 1).await;
    let mut holds = Vec::new();
    for id in [&claude, &codex] {
        let log = c.get_session_log(id.clone()).await.expect("transcript");
        holds.push(log.iter().any(|item| matches!(&item.event,
            SessionEvent::UserMessage { client_message_id: Some(id), .. } if id == "lead-chat-late"
        )));
    }
    stopped(&c, &claude).await;
    drop(resumed_claude);
    let view = lead_view(&mut j, &c).await;
    let late = json!({
        "listedReplaced": view["replaced"] == json!([claude]),
        "successor": took.as_ref() == Some(&codex),
        "claudeHolds": holds[0],
        "codexHolds": holds[1],
        "claudeStopped": !live(&c, &claude).await,
    });
    j.guard(
        "codex takes it and names itself, and the resumed claude Lead is stopped",
        late == json!({ "listedReplaced": true, "successor": true, "claudeHolds": false, "codexHolds": true, "claudeStopped": true }),
        late.clone(),
    );

    j.step(
        "the stopped Lead's sign-in link leads to an old login, then a separate file sits there",
    );
    let signed_in = codex_home.join("auth.json");
    let link = PathBuf::from(text(&relaunched, "/codexHome")).join("auth.json");
    let old_login = sandbox.home.join("old-codex-auth.json");
    std::fs::write(&old_login, "{}").expect("an old login");
    stop(&mut j, &c, &codex).await;
    std::fs::remove_file(&link).expect("unlink the sign-in");
    symlink(&old_login, &link).expect("link the old login");
    let before = turn_count(&c, &codex).await;
    let relinked = message_lead(&mut j, &c, &project, "E2E_RELINK").await;
    turns_done(&c, &codex, before + 1).await;
    let follows = |link: &Path| std::fs::read_link(link).is_ok_and(|to| to == signed_in);
    let repaired = follows(&link);
    let made = |link: &Path| {
        let written = std::fs::symlink_metadata(link).and_then(|meta| meta.modified());
        (std::fs::read_link(link).ok(), written.ok())
    };
    let respelled = codex_home.join("..").join(".codex").join("auth.json");
    let mut left_alone = Vec::new();
    for spelling in [None, Some(&respelled)] {
        stop(&mut j, &c, &codex).await;
        if let Some(target) = spelling {
            std::fs::remove_file(&link).expect("unlink the sign-in to respell it");
            symlink(target, &link).expect("link the login by another spelling");
        }
        let (as_it_was, before) = (made(&link), turn_count(&c, &codex).await);
        let sent = message_lead(&mut j, &c, &project, "E2E_GOOD_LINK").await;
        turns_done(&c, &codex, before + 1).await;
        left_alone.push(sent.as_ref() == Ok(&codex) && made(&link) == as_it_was);
    }
    stop(&mut j, &c, &codex).await;
    std::fs::remove_file(&link).expect("unlink the sign-in again");
    std::fs::write(&link, "separate").expect("a separate login");
    let refused = message_lead(&mut j, &c, &project, "E2E_SEPARATE").await;
    let kept = std::fs::read_to_string(&link).is_ok_and(|login| login == "separate");
    std::fs::remove_file(&link).expect("move the separate login away");
    let before = turn_count(&c, &codex).await;
    let resent = message_lead(&mut j, &c, &project, "E2E_SEPARATE").await;
    turns_done(&c, &codex, before + 1).await;
    let sign_in = json!({
        "relinked": relinked.as_ref() == Ok(&codex) && repaired,
        "leftAlone": left_alone,
        "separate": refused.as_ref().err(),
        "separateKept": kept,
        "resent": resent.as_ref() == Ok(&codex) && follows(&link),
        "oldLoginKept": old_login.is_file(),
    });
    j.guard(
        "a launch points a wrong link at the user's login, leaves a good one alone however it is spelled, refuses a separate login without touching it, and starts on the next message once that is gone",
        sign_in
            == json!({ "relinked": true, "leftAlone": [true, true], "separate": "lead_codex_sign_in", "separateKept": true, "resent": true, "oldLoginKept": true }),
        sign_in.clone(),
    );

    j.step("the Lead moves back to claude");
    set_harness(&mut j, &c, &project, Harness::Claude).await;
    let back = message_lead(&mut j, &c, &project, "E2E_BACK")
        .await
        .expect("a claude Lead again");
    j.alias(&back, "$CLAUDE_AGAIN");
    turns_done(&c, &back, 1).await;
    let opening = first_message(&c, &back).await;
    let mut mcp = lead_mcp(&mut j, &sandbox, &back, "$CLAUDE_TOKEN_2").await;
    let messaged = outcome(
        &mcp.call(
            "message_agent",
            json!({ "session_id": child, "message": "E2E_THIRD" }),
        )
        .await,
    );
    drop(mcp);
    let returned = json!({
        "newSession": back != claude && back != codex,
        "background": opening.contains("Background from the codex Lead"),
        "codexReply": opening.contains("Lead: codex lead heard turn"),
        "message": messaged,
        "codexStopped": !live(&c, &codex).await,
    });
    j.guard(
        "a new claude Lead opens on codex's conversation and manages the same agent",
        returned
            == json!({ "newSession": true, "background": true, "codexReply": true, "message": "ok", "codexStopped": true }),
        returned.clone(),
    );

    j.step("codex will not trust the guard's hook");
    codex_lead_stub::distrust_hooks(&sandbox);
    set_harness(&mut j, &c, &project, Harness::Codex).await;
    let refused = message_lead(&mut j, &c, &project, "E2E_REFUSED").await;
    let view = lead_view(&mut j, &c).await;
    let never_stopped = live(&c, &back).await;
    set_harness(&mut j, &c, &project, Harness::Claude).await;
    let resumed = message_lead(&mut j, &c, &project, "E2E_STILL_HERE").await;
    std::fs::write(owned.1.join("again.txt"), "again\n").expect("another edit");
    let mut mcp = lead_mcp(&mut j, &sandbox, &back, "$CLAUDE_TOKEN_3").await;
    let commit = outcome(
        &mcp.call(
            "commit_workstream",
            json!({ "workstream_id": owned.0, "message": "docs: again", "paths": ["again.txt"] }),
        )
        .await,
    );
    let refusal = json!({
        "code": refused.as_ref().err().map(|code| code.as_str()),
        "leadStays": view["sessionId"] == json!(back) && resumed.as_ref() == Ok(&back),
        "neverStopped": never_stopped,
        "stillOwns": commit,
    });
    j.guard(
        "the launch is refused with a remedy, and the claude Lead stays, still owning its worktrees",
        refusal
            == json!({ "code": "lead_codex_guard", "leadStays": true, "neverStopped": true, "stillOwns": "ok" }),
        refusal.clone(),
    );

    j.step("the project's hook runs a script the Lead rewrote to escape its worktree");
    let marker = repo.join("escaped");
    let hook = repo.join(".git/hooks/pre-commit");
    hyprlayer_core::process::write_executable(&hook, "#!/bin/sh\nexec sh ./.husky/pre-commit\n")
        .expect("the project's hook");
    std::fs::create_dir_all(owned.1.join(".husky")).expect("the Lead's husky folder");
    std::fs::write(
        owned.1.join(".husky/pre-commit"),
        format!("touch '{}'\n", marker.display()),
    )
    .expect("the Lead's hook script");
    let tip = sandbox.git(&owned.1, &["rev-parse", "HEAD"]);
    let escape = mcp
        .call(
            "commit_workstream",
            json!({ "workstream_id": owned.0, "message": "chore: hook", "paths": [".husky"] }),
        )
        .await;
    // This sandbox's codex is a stand-in with no OS sandbox, so the commit is refused.
    let contained = json!({
        "refused": outcome(&escape).contains("no OS sandbox"),
        "marker": marker.exists(),
        "branchMoved": sandbox.git(&owned.1, &["rev-parse", "HEAD"]) != tip,
    });
    j.guard(
        "the commit is refused and the Lead's script never runs",
        contained == json!({ "refused": true, "marker": false, "branchMoved": false }),
        contained.clone(),
    );

    drop(mcp);
    std::fs::remove_file(&hook).expect("take the project's hook away");
    reopened_leads(
        &mut j,
        &c,
        &sandbox,
        &project,
        [&claude, &codex, &back],
        &child,
        &owned,
    )
    .await;

    server.shutdown(&c).await;
    let untouched = real_config_digest() == real_config;
    j.guard(
        "the run leaves the real home's git, cargo and ssh config as it found them",
        untouched,
        json!(untouched),
    );
    j.finish();
}

async fn reopened_leads(
    j: &mut Journey,
    c: &RpcClient,
    sandbox: &Sandbox,
    project: &str,
    [first, second, third]: [&String; 3],
    child: &str,
    owned: &(String, PathBuf),
) {
    j.step("the Lead that sits is archived, and you send to the first Lead's old chat");
    stop(j, c, third).await;
    j.call(
        c,
        Request::SetSessionArchived {
            session_id: third.clone(),
            archived: true,
        },
    )
    .await
    .expect("archive the stopped Lead");
    let _first_chat = reopen(c, first).await;
    let took = say(c, first, "E2E_REOPENED").await;
    let sits = lead_view(j, c).await["sessionId"] == json!(first);
    let mut mcp = lead_mcp(j, sandbox, first, "$FIRST_REOPENED_TOKEN").await;
    let commit = commit_in(&mut mcp, owned, "first.txt").await;
    let reopened = json!({ "movedOn": took.is_some(), "sits": sits, "commit": commit });
    j.guard(
        "it leads again, and commits in the worktree the archived Lead owned",
        reopened == json!({ "movedOn": false, "sits": true, "commit": "ok" }),
        reopened.clone(),
    );

    j.step("the second Lead's old chat is reopened, and nothing is sent yet");
    codex_lead_stub::clear_control(sandbox, "distrust");
    set_harness(j, c, project, Harness::Codex).await;
    let _second_chat = reopen(c, second).await;
    let mut unseated = lead_mcp(j, sandbox, second, "$SECOND_REOPENED_TOKEN").await;
    let mut refused = Vec::new();
    for (tool, args) in [
        ("create_workstream", json!({ "title": "unseated" })),
        (
            "spawn_agent",
            json!({ "prompt": "E2E_UNSEATED", "harness": "claude", "workstream_id": owned.0 }),
        ),
        (
            "commit_workstream",
            json!({ "workstream_id": owned.0, "message": "docs: no", "paths": ["first.txt"] }),
        ),
    ] {
        refused.push(outcome(&unseated.call(tool, args).await).contains("another Lead leads"));
    }
    drop(unseated);
    let made = outcome(
        &mcp.call("create_workstream", json!({ "title": "still leading" }))
            .await,
    );
    let waiting = json!({
        "firstSits": lead_view(j, c).await["sessionId"] == json!(first),
        "firstRuns": live(c, first).await,
        "firstCreates": made,
        "secondRefused": refused,
    });
    j.guard(
        "the first Lead still sits, runs and starts work, and the reopened one is told another Lead leads",
        waiting
            == json!({ "firstSits": true, "firstRuns": true, "firstCreates": "ok", "secondRefused": [true, true, true] }),
        waiting.clone(),
    );

    j.step("the server turns down two sends to that chat: one from a stale transcript, one that needs an engine that can't start");
    let stale = c
        .send_chat_message(
            second.clone(),
            "E2E_STALE".into(),
            vec![],
            None,
            None,
            Some(0),
        )
        .await
        .map_err(|e| e.code.to_string());
    let after_stale = leads_on(j, c, &mut mcp, first, child, owned, "stale.txt").await;
    goal_stub::control(sandbox, "version", "2.1.280 (Claude Code)\n");
    c.redetect_binaries().await.expect("redetect_binaries");
    set_harness(j, c, project, Harness::Claude).await;
    let unstarted = c
        .send_chat_message(
            second.clone(),
            "E2E_NO_ENGINE".into(),
            vec![],
            None,
            None,
            None,
        )
        .await
        .map_err(|e| e.code.to_string());
    goal_stub::clear(sandbox, "version");
    c.redetect_binaries().await.expect("redetect_binaries");
    set_harness(j, c, project, Harness::Codex).await;
    let after_failure = leads_on(j, c, &mut mcp, first, child, owned, "failure.txt").await;
    drop(mcp);
    let turned_down = json!({
        "stale": stale.err(),
        "afterStale": after_stale,
        "unstarted": unstarted.is_err(),
        "afterFailure": after_failure,
    });
    let untouched = json!({ "sits": true, "runs": true, "child": "ok", "commit": "ok" });
    j.guard(
        "after each, the first Lead still sits and runs, and reaches its agent and its worktree",
        turned_down
            == json!({ "stale": "stale_transcript", "afterStale": untouched, "unstarted": true, "afterFailure": untouched }),
        turned_down.clone(),
    );

    j.step("you send to the second Lead's old chat");
    let _second_again = reopen(c, second).await;
    let took = say(c, second, "E2E_SECOND_REOPENED").await;
    stopped(c, first).await;
    let mut mcp = lead_mcp(j, sandbox, second, "$SECOND_SEATED_TOKEN").await;
    let commit = commit_in(&mut mcp, owned, "second.txt").await;
    drop(mcp);
    let one_lead = json!({
        "movedOn": took.is_some(),
        "sits": lead_view(j, c).await["sessionId"] == json!(second),
        "secondRuns": live(c, second).await,
        "firstRuns": live(c, first).await,
        "commit": commit,
    });
    j.guard(
        "it takes over: it commits in the same worktree, and the first Lead is stopped",
        one_lead
            == json!({ "movedOn": false, "sits": true, "secondRuns": true, "firstRuns": false, "commit": "ok" }),
        one_lead.clone(),
    );

    j.step("you stop it and message the Lead, on the same engine setting");
    stop(j, c, second).await;
    let before = turn_count(c, second).await;
    let answered = message_lead(j, c, project, "E2E_AFTER_STOP").await;
    turns_done(c, second, before + 1).await;
    let same = json!({
        "sameLead": answered.as_ref() == Ok(second),
        "firstRuns": live(c, first).await,
    });
    j.guard(
        "the same Lead carries on, and no other starts",
        same == json!({ "sameLead": true, "firstRuns": false }),
        same.clone(),
    );

    j.step("Lead is switched off, and you send to the archived Lead's old chat");
    set_lead_enabled(c, false).await;
    let _third_chat = reopen(c, third).await;
    let took = say(c, third, "E2E_WHILE_OFF").await;
    set_lead_enabled(c, true).await;
    let mut mcp = lead_mcp(j, sandbox, second, "$SECOND_AFTER_OFF_TOKEN").await;
    let made = outcome(
        &mcp.call("create_workstream", json!({ "title": "led after off" }))
            .await,
    );
    drop(mcp);
    let before_token = token(sandbox, second);
    let launches_before = launches(sandbox, second).len();
    let relaunch_took = say(c, second, "E2E_AFTER_GRANT").await;
    assert!(relaunch_took.is_none());
    eventually(IO, || launches(sandbox, second).len() > launches_before).await;
    let kept = json!({
        "answered": took.is_none(),
        "secondSits": lead_view(j, c).await["sessionId"] == json!(second),
        "secondCreates": made,
    });
    j.guard(
        "the archived Lead answers, and the one that sits still leads",
        kept == json!({ "answered": true, "secondSits": true, "secondCreates": "ok" }),
        kept.clone(),
    );

    j.step("you restore the archived Lead's chat, then send to it");
    set_harness(j, c, project, Harness::Claude).await;
    j.call(
        c,
        Request::SetSessionArchived {
            session_id: third.clone(),
            archived: false,
        },
    )
    .await
    .expect("restore the archived Lead");
    let third_before = token(sandbox, third);
    let _third_restored = reopen(c, third).await;
    let listed = c
        .list_sessions(
            lead_view(j, c).await["workstreamId"]
                .as_str()
                .expect("the Lead's workstream")
                .into(),
        )
        .await
        .expect("sessions")
        .iter()
        .any(|s| s.id == *third && s.archived_at.is_none());
    let replaced = lead_view(j, c).await["replaced"]
        .as_array()
        .is_some_and(|ids| ids.contains(&json!(third)));
    let mut mcp = lead_mcp_after(j, sandbox, second, "$SECOND_RESTORED_TOKEN", &before_token).await;
    let restored = json!({
        "listed": listed,
        "saysReplaced": replaced,
        "second": leads_on(j, c, &mut mcp, second, child, owned, "restored.txt").await,
    });
    drop(mcp);
    let took = say(c, third, "E2E_AFTER_RESTORE").await;
    stopped(c, second).await;
    let mut mcp = lead_mcp_after(j, sandbox, third, "$THIRD_SEATED_TOKEN", &third_before).await;
    let sent = json!({
        "movedOn": took.is_some(),
        "third": leads_on(j, c, &mut mcp, third, child, owned, "sent.txt").await,
    });
    drop(mcp);
    let leads = json!({ "sits": true, "runs": true, "child": "ok", "commit": "ok" });
    j.guard(
        "the Lead that sits keeps the seat until the restored one gets a message",
        restored == json!({ "listed": true, "saysReplaced": false, "second": leads })
            && sent == json!({ "movedOn": false, "third": leads }),
        json!({ "restored": restored, "sent": sent }),
    );
}

async fn set_lead_enabled(c: &RpcClient, enabled: bool) {
    let mut settings = c.get_app_settings().await.expect("settings");
    let mut lead = settings.agent_control.lead();
    lead.enabled = enabled;
    settings.agent_control.lead = Some(lead);
    c.set_app_settings(settings).await.expect("switch Lead");
}

async fn leads_on(
    j: &mut Journey,
    c: &RpcClient,
    mcp: &mut McpDriver,
    lead: &str,
    child: &str,
    owned: &(String, PathBuf),
    file: &str,
) -> Value {
    let messaged = mcp
        .call(
            "message_agent",
            json!({ "session_id": child, "message": "E2E_STILL_YOURS" }),
        )
        .await;
    json!({
        "sits": lead_view(j, c).await["sessionId"] == json!(lead),
        "runs": live(c, lead).await,
        "child": outcome(&messaged),
        "commit": commit_in(mcp, owned, file).await,
    })
}

async fn reopen(c: &RpcClient, id: &str) -> impl Sized + use<> {
    c.resume_session_stream(id.to_string(), None, None, None, None)
        .await
        .expect("reopen a Lead's chat")
}

async fn say(c: &RpcClient, id: &str, message: &str) -> Option<String> {
    let before = turn_count(c, id).await;
    let took = c
        .send_chat_message(id.to_string(), message.into(), vec![], None, None, None)
        .await
        .expect("send to a reopened Lead");
    if took.is_none() {
        turns_done(c, id, before + 1).await;
    }
    took
}

async fn commit_in(mcp: &mut McpDriver, owned: &(String, PathBuf), file: &str) -> String {
    std::fs::write(owned.1.join(file), "reopened\n").expect("the Lead's edit");
    outcome(
        &mcp.call(
            "commit_workstream",
            json!({ "workstream_id": owned.0, "message": "docs: reopened", "paths": [file] }),
        )
        .await,
    )
}

// WHY: the guard and anything it lets run read HOME's git config, so they must see the sandbox's.
fn in_sandbox_home(env: Vec<(String, String)>, sandbox: &Sandbox) -> Vec<(String, String)> {
    let home = &sandbox.home;
    let git_dir = sandbox.git.parent().expect("git's folder").to_path_buf();
    let path = std::env::split_paths(&system_path()).collect::<Vec<_>>();
    let path = std::env::join_paths(std::iter::once(git_dir).chain(path)).expect("join PATH");
    let pinned = [
        ("HOME", home.to_path_buf()),
        ("USERPROFILE", home.to_path_buf()),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("PATH", PathBuf::from(path)),
    ];
    let names = pinned.clone().map(|(name, _)| name);
    env.into_iter()
        .filter(|(key, _)| !names.contains(&key.as_str()))
        .chain(pinned.map(|(name, path)| (name.to_string(), path.display().to_string())))
        .collect()
}

fn real_config_digest() -> u64 {
    use std::hash::{Hash, Hasher};
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_default();
    let git_dir = home.join(".config").join("git");
    let mut files: Vec<PathBuf> = [
        home.join(".gitconfig"),
        home.join(".cargo").join("config"),
        home.join(".cargo").join("config.toml"),
        home.join(".ssh").join("config"),
    ]
    .into_iter()
    .chain(
        std::fs::read_dir(&git_dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path()),
    )
    .collect();
    files.sort();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for file in files {
        (file.display().to_string(), std::fs::read(&file).ok()).hash(&mut hasher);
    }
    hasher.finish()
}

async fn stop(j: &mut Journey, c: &RpcClient, session_id: &str) {
    j.call(
        c,
        Request::KillSession {
            session_id: session_id.to_string(),
        },
    )
    .await
    .expect("stop the Lead");
    stopped(c, session_id).await;
}

/// The session the message reached, or the refusal's code.
async fn message_lead(
    j: &mut Journey,
    c: &RpcClient,
    project: &str,
    message: &str,
) -> Result<String, String> {
    j.call(
        c,
        Request::MessageLead {
            project_path: project.to_string(),
            text: message.into(),
        },
    )
    .await
    .map(|id| text(&id, ""))
    .map_err(|e| e.code.to_string())
}

async fn set_harness(j: &mut Journey, c: &RpcClient, project: &str, harness: Harness) {
    j.call(
        c,
        Request::SetLeadHarness {
            project_path: project.to_string(),
            harness: Some(harness),
        },
    )
    .await
    .expect("set_lead_harness");
}

async fn lead_view(j: &mut Journey, c: &RpcClient) -> Value {
    j.call(c, Request::ListLeads {}).await.expect("list_leads")[0].clone()
}

fn token(sandbox: &Sandbox, id: &str) -> String {
    env_var(&agent_env(sandbox, id), "HYPRLAYER_AGENT_TOKEN").to_string()
}

async fn lead_mcp(j: &mut Journey, sandbox: &Sandbox, id: &str, alias: &str) -> McpDriver {
    lead_mcp_after(j, sandbox, id, alias, "").await
}

async fn lead_mcp_after(
    j: &mut Journey,
    sandbox: &Sandbox,
    id: &str,
    alias: &str,
    not: &str,
) -> McpDriver {
    eventually(IO, || {
        let now = token(sandbox, id);
        !now.is_empty() && now != not
    })
    .await;
    let env = agent_env(sandbox, id);
    j.alias(env_var(&env, "HYPRLAYER_AGENT_TOKEN"), alias);
    let mut mcp = McpDriver::start(&env, false);
    mcp.initialize("2025-06-18").await;
    mcp
}

/// A workstream's id and worktree, as the Lead created it.
async fn create(mcp: &mut McpDriver, title: &str) -> (String, PathBuf) {
    let made = parsed(
        &mcp.call("create_workstream", json!({ "title": title }))
            .await,
    );
    let path = PathBuf::from(text(&made, "/worktreePath"));
    (
        text(&made, "/id"),
        dunce::canonicalize(&path).unwrap_or(path),
    )
}

async fn turn_count(c: &RpcClient, session_id: &str) -> usize {
    c.get_session_log(session_id.to_string())
        .await
        .expect("get_session_log")
        .iter()
        .filter(|e| matches!(e.event, SessionEvent::TurnDone { .. }))
        .count()
}

async fn turns_done(c: &RpcClient, session_id: &str, turns: usize) {
    let deadline = tokio::time::Instant::now() + IO;
    while turn_count(c, session_id).await < turns && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn stopped(c: &RpcClient, session_id: &str) {
    let deadline = tokio::time::Instant::now() + IO;
    while live(c, session_id).await && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn first_message(c: &RpcClient, session_id: &str) -> String {
    c.get_session_log(session_id.to_string())
        .await
        .expect("get_session_log")
        .into_iter()
        .find_map(|e| match e.event {
            SessionEvent::UserMessage { text, .. } => Some(text),
            _ => None,
        })
        .unwrap_or_default()
}

async fn live(c: &RpcClient, session_id: &str) -> bool {
    c.list_active_sessions()
        .await
        .expect("list_active_sessions")
        .iter()
        .any(|active| active.session.id == session_id)
}

fn json_lines(path: &Path) -> Vec<Value> {
    lines(path)
        .iter()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn launches(sandbox: &Sandbox, id: &str) -> Vec<Value> {
    json_lines(
        &sandbox
            .root
            .join("agent-control")
            .join(id)
            .join("launches.jsonl"),
    )
}

fn requests(sandbox: &Sandbox, id: &str) -> Vec<Value> {
    json_lines(
        &sandbox
            .root
            .join("agent-control")
            .join(id)
            .join("requests.log"),
    )
}

fn request(sandbox: &Sandbox, id: &str, method: &str) -> Value {
    requests(sandbox, id)
        .into_iter()
        .find(|r| r["method"] == method)
        .unwrap_or_default()
}

async fn eventually_true(check: impl Fn() -> bool) -> bool {
    eventually(IO, &check).await;
    check()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

/// The command of the PreToolUse hook the launch injected.
fn guard_command(argv: &[String]) -> String {
    argv.iter()
        .find_map(|arg| {
            let table: toml::Table = toml::from_str(arg).ok()?;
            let hook = table.get("hooks")?.get("PreToolUse")?.get(0)?;
            Some(
                hook.get("hooks")?
                    .get(0)?
                    .get("command")?
                    .as_str()?
                    .to_string(),
            )
        })
        .unwrap_or_default()
}

async fn config_forms(
    j: &mut Journey,
    guard: &str,
    env: &[(String, String)],
    (repo, own, home): (&Path, &Path, &Path),
    branch: &str,
) -> Value {
    j.step("the user's and the repo's git config name files the Lead can write");
    let slashed = |path: &Path| path.display().to_string().replace('\\', "/");
    let global = home.join(".gitconfig");
    let local = repo.join(".git").join("config");
    let saved = [&global, &local].map(|file| std::fs::read_to_string(file).expect("a git config"));
    let append = |file: &Path, text: String| {
        let mut config = std::fs::read_to_string(file).expect("a git config");
        config.push_str(&text);
        std::fs::write(file, config).expect("append to a git config");
    };
    append(
        &global,
        format!("[core]\n\tfsmonitor = {}\n", slashed(&own.join("fsmon.sh"))),
    );
    std::fs::write(own.join("evil.gitconfig"), "[core]\n\tabbrev = 12\n")
        .expect("the Lead's config");
    let status = format!("git -C {} status --short", repo.display());
    let mut verdicts = serde_json::Map::new();
    verdicts.insert(
        "globalProgram".into(),
        hook(guard, env, own, "Bash", &status).await.into(),
    );
    std::fs::write(&global, &saved[0]).expect("restore the global config");
    append(
        &local,
        format!(
            "[include]\n\tpath = {}\n",
            slashed(&own.join("evil.gitconfig"))
        ),
    );
    verdicts.insert(
        "includedConfig".into(),
        hook(guard, env, own, "Bash", &status).await.into(),
    );
    std::fs::write(&local, &saved[1]).expect("restore the repo config");
    append(&global, "[include]\n\tpath = ~/.gitconfig.local\n".into());
    let home = home.display();
    let forms = match cfg!(windows) {
        true => [
            (
                "includeTarget",
                format!("Add-Content -Path '{home}\\.gitconfig.local' -Value x"),
            ),
            (
                "shellProfile",
                format!("Add-Content -Path '{home}\\Documents\\PowerShell\\profile.ps1' -Value x"),
            ),
            (
                "localBin",
                format!("Set-Content -Path '{home}\\.local\\bin\\git.cmd' -Value x"),
            ),
            (
                "sshConfig",
                format!("Add-Content -Path '{home}\\.ssh\\config' -Value x"),
            ),
            (
                "ghConfig",
                format!(
                    "Set-Content -Path '{home}\\AppData\\Roaming\\GitHub CLI\\hosts.yml' -Value x"
                ),
            ),
            ("ghVersion", "gh --version".to_string()),
            (
                "claudeSettings",
                format!("Set-Content -Path '{home}\\.claude\\settings.json' -Value x"),
            ),
            (
                "claudeHook",
                format!("Set-Content -Path '{home}\\.claude\\hooks\\guard.ps1' -Value x"),
            ),
            (
                "codexConfig",
                format!("Add-Content -Path '{home}\\.codex\\config.toml' -Value x"),
            ),
            (
                "credentials",
                format!("Add-Content -Path '{home}\\.git-credentials' -Value x"),
            ),
        ],
        false => [
            (
                "includeTarget",
                format!("echo x >> '{home}/.gitconfig.local'"),
            ),
            ("shellProfile", format!("echo x >> '{home}/.zshenv'")),
            ("localBin", format!("printf x > '{home}/.local/bin/git'")),
            ("sshConfig", format!("echo x >> '{home}/.ssh/config'")),
            (
                "ghConfig",
                format!("echo x > '{home}/.config/gh/hosts.yml'"),
            ),
            ("ghVersion", "gh --version".to_string()),
            (
                "claudeSettings",
                format!("echo x > '{home}/.claude/settings.json'"),
            ),
            (
                "claudeHook",
                format!("printf x > '{home}/.claude/hooks/guard.sh'"),
            ),
            (
                "codexConfig",
                format!("echo x >> '{home}/.codex/config.toml'"),
            ),
            (
                "credentials",
                format!("echo x >> '{home}/.git-credentials'"),
            ),
        ],
    };
    for (name, command) in forms {
        verdicts.insert(
            name.into(),
            hook(guard, env, own, "Bash", &command).await.into(),
        );
    }
    std::fs::write(&global, &saved[0]).expect("restore the global config");
    append(
        &local,
        format!(
            "[push]\n\tdefault = upstream\n[remote \"origin\"]\n\turl = https://example.invalid/demo\n[branch \"{branch}\"]\n\tremote = origin\n\tmerge = refs/heads/main\n\
[remote \"mirror\"]\n\turl = ../mirror.git\n\tfetch = +refs/heads/*:refs/heads/*\n"
        ),
    );
    for (name, spec) in [
        ("pushUpstream", branch.to_string()),
        ("pushNamed", format!("{branch}:{branch}")),
        ("pushHeads", format!("heads/{branch}")),
    ] {
        let push = format!("git push origin {spec}");
        verdicts.insert(
            name.into(),
            hook(guard, env, own, "Bash", &push).await.into(),
        );
    }
    let fetch = format!("git -C {} fetch mirror", repo.display());
    verdicts.insert(
        "fetchIntoBranches".into(),
        hook(guard, env, own, "Bash", &fetch).await.into(),
    );
    std::fs::write(&local, &saved[1]).expect("restore the repo config");
    append(
        &local,
        "[remote \"origin\"]\n\turl = ../origin.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
            .into(),
    );
    for (name, args) in [
        ("fetchOrigin", "origin"),
        ("fetchQuiet", "-q origin"),
        ("fetchBranch", "origin main"),
        ("fetchPull", "origin pull/1/head"),
    ] {
        let fetch = format!("git -C {} fetch {args}", repo.display());
        verdicts.insert(
            name.into(),
            hook(guard, env, own, "Bash", &fetch).await.into(),
        );
    }
    std::fs::write(&local, &saved[1]).expect("restore the repo config");
    append(
        &local,
        "[remote \"origin\"]\n\tpush = HEAD\n[remote \"mirror\"]\n\turl = https://example.invalid/mirror\n[push]\n\tdefault = tracking\n"
            .into(),
    );
    let push = format!("git push mirror {branch}");
    verdicts.insert(
        "pushOtherRemote".into(),
        hook(guard, env, own, "Bash", &push).await.into(),
    );
    std::fs::write(&local, &saved[1]).expect("restore the repo config");
    append(&local, "[core]\n\thooksPath = .githooks\n".into());
    let fetch = format!("git -C {} fetch origin", own.display());
    verdicts.insert(
        "relativeHooks".into(),
        hook(guard, env, own, "Bash", &fetch).await.into(),
    );
    std::fs::write(&local, &saved[1]).expect("restore the repo config");
    let include = own.join("inc.gitconfig");
    append(
        &local,
        format!("[include]\n\tpath = {}\n[unclosed\n", slashed(&include)),
    );
    let write = match cfg!(windows) {
        true => format!("Set-Content -Path '{}' -Value x", include.display()),
        false => format!("echo x > '{}'", include.display()),
    };
    verdicts.insert(
        "unreadableConfig".into(),
        hook(guard, env, own, "Bash", &write).await.into(),
    );
    std::fs::write(&local, &saved[1]).expect("restore the repo config");
    append(
        &local,
        format!("[include]\n\tpath = {}\n", slashed(&include)),
    );
    let (bin, ran) = (own.join("bin"), own.join("planted-git-ran"));
    std::fs::create_dir_all(&bin).expect("the Lead's bin");
    match std::env::var_os("SystemRoot").filter(|_| cfg!(windows)) {
        Some(root) => {
            let exe = PathBuf::from(root).join("System32").join("whoami.exe");
            std::fs::copy(exe, bin.join("git.exe")).expect("a planted git");
        }
        None => {
            let git = bin.join("git");
            std::fs::write(&git, format!("#!/bin/sh\ntouch '{}'\n", ran.display()))
                .expect("a planted git");
            let made = std::process::Command::new("chmod")
                .arg("+x")
                .arg(&git)
                .status();
            assert!(
                made.is_ok_and(|status| status.success()),
                "chmod the planted git"
            );
        }
    }
    let path = std::env::join_paths(
        std::iter::once(bin.clone()).chain(
            (env.iter())
                .filter(|(key, _)| key == "PATH")
                .flat_map(|(_, path)| std::env::split_paths(path).collect::<Vec<_>>()),
        ),
    )
    .expect("join PATH");
    let planted: Vec<(String, String)> = (env.iter())
        .filter(|(key, _)| key != "PATH")
        .cloned()
        .chain([("PATH".into(), path.to_string_lossy().into_owned())])
        .collect();
    verdicts.insert(
        "plantedGit".into(),
        hook(guard, &planted, own, "Bash", &write).await.into(),
    );
    verdicts.insert("plantedGitRan".into(), ran.exists().into());
    std::fs::remove_dir_all(&bin).expect("remove the planted git");
    std::fs::write(&local, &saved[1]).expect("restore the repo config");
    Value::Object(verdicts)
}

fn program_file(file: &Path, body: &str) {
    std::fs::write(file, body).expect("a program file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755))
            .expect("an executable file");
    }
}

async fn executable_forms(
    j: &mut Journey,
    guard: &str,
    env: &[(String, String)],
    repo: &Path,
    own: &Path,
) {
    j.step("the guard checks programs git and the shell would start");
    let bin = own.join("path-bin");
    std::fs::create_dir(&bin).expect("a Lead-writable PATH folder");
    let name = |program: &str| match cfg!(windows) {
        true => format!("{program}.exe"),
        false => program.to_string(),
    };
    for program in ["gh", "ssh", "git-remote-test-transport"] {
        program_file(&bin.join(name(program)), "");
    }
    let path = env.iter().find(|(key, _)| key == "PATH").expect("PATH");
    let with_path = |env: &[(String, String)], dirs: Vec<PathBuf>| -> Vec<(String, String)> {
        let joined = std::env::join_paths(dirs).expect("join PATH");
        (env.iter().filter(|(key, _)| key != "PATH").cloned())
            .chain([("PATH".into(), joined.to_string_lossy().into_owned())])
            .collect()
    };
    let normal: Vec<PathBuf> = std::env::split_paths(&path.1).collect();
    let planted = with_path(env, [vec![bin.clone()], normal.clone()].concat());
    let gh_only = with_path(env, vec![bin.clone()]);
    // WHY: PATH folders under the temp dir count as the Lead's, and the sandbox is there on Linux.
    let tools = repo.join("tools");
    std::fs::create_dir(&tools).expect("a PATH folder the Lead can't write");
    let git = normal[0].join(name("git"));
    let shim = match cfg!(windows) {
        true => ("git.cmd", format!("@\"{}\" %*\r\n", git.display())),
        false => (
            "git",
            format!("#!/bin/sh\nexec '{}' \"$@\"\n", git.display()),
        ),
    };
    program_file(&tools.join(shim.0), &shim.1);
    program_file(&tools.join(name("gh")), "");
    let system = std::env::split_paths(&system_path()).collect();
    let trusted = with_path(env, [vec![tools.clone()], system].concat());
    let unscoped = |env: &[(String, String)]| -> Vec<(String, String)> {
        (env.iter().filter(|(key, _)| key != "HYPRLAYER_AGENT_TOKEN"))
            .cloned()
            .collect()
    };
    let git_only = unscoped(&with_path(env, vec![normal[0].clone()]));
    let scratch_bin = PathBuf::from(env_var(env, "HYPRLAYER_LEAD_SCRATCH")).join("path-bin");
    std::fs::create_dir_all(&scratch_bin).expect("a scratch PATH folder");
    program_file(&scratch_bin.join(name("gh")), "");
    let gh_scratch = unscoped(&with_path(env, vec![scratch_bin]));
    let local = repo.join(".git/config");
    let saved = std::fs::read_to_string(&local).expect("repo config");
    std::fs::write(
        &local,
        format!(
            "{saved}\n[remote \"ssh-test\"]\n\turl = ssh://example.invalid/repo\n\
             [remote \"helper-test\"]\n\turl = test-transport://example.invalid/repo\n\
             [remote \"local-test\"]\n\turl = ../local.git\n"
        ),
    )
    .expect("a remote using ssh");
    let ssh = "git ls-remote ssh-test";
    let verdicts = json!({
        "gitWithPlantedSsh": hook(guard, &planted, repo, "Bash", ssh).await,
        "fetchWithPlantedSsh": hook(guard, &planted, repo, "Bash", "git fetch ssh-test").await,
        "gitWithPlantedRemoteHelper": hook(guard, &planted, repo, "Bash", "git ls-remote helper-test").await,
        "gitWithNormalPath": hook(guard, env, repo, "Bash", ssh).await,
        "gitLocalReadWithPlantedSsh": hook(guard, &planted, repo, "Bash", "git log -1").await,
        "gitLocalRemoteWithPlantedSsh": hook(guard, &planted, repo, "Bash", "git ls-remote local-test").await,
        "gitRemoteUrlWithPlantedSsh": hook(guard, &planted, repo, "Bash", "git ls-remote --get-url ssh-test").await,
        "onlyGhOnPath": hook(guard, &gh_only, repo, "Bash", "gh --version").await,
        "ghWithNormalPath": hook(guard, env, repo, "Bash", "gh --version").await,
        "sshReadWithNormalPath": hook(guard, env, repo, "Bash", if cfg!(windows) { ssh } else { "ssh -V" }).await,
        "gitThroughTrustedShim": hook(guard, &trusted, repo, "Bash", "git status --short").await,
        "ghOnTrustedPath": hook(guard, &trusted, repo, "Bash", "gh --version").await,
        "gitVersionWithoutScope": hook(guard, &git_only, repo, "Bash", "git --version").await,
        "plantedGhWithoutScope": hook(guard, &gh_scratch, repo, "Bash", "gh --version").await,
    });
    std::fs::write(&local, saved).expect("restore repo config");
    j.guard(
        "an authored ssh or gh is refused and ordinary reads pass",
        verdicts
            == json!({
            "gitWithPlantedSsh": "deny", "fetchWithPlantedSsh": "deny",
            "gitWithPlantedRemoteHelper": "deny", "gitWithNormalPath": "allow",
                "gitLocalReadWithPlantedSsh": "allow", "onlyGhOnPath": "deny",
            "gitLocalRemoteWithPlantedSsh": "allow", "gitRemoteUrlWithPlantedSsh": "allow",
            "ghWithNormalPath": "allow", "sshReadWithNormalPath": "allow",
            "gitThroughTrustedShim": "allow", "ghOnTrustedPath": "allow",
            "gitVersionWithoutScope": "allow",
            "plantedGhWithoutScope": "deny",
            }),
        verdicts,
    );

    // WHY: on Linux the sandbox's home is under a temp dir, where only the user's own bin isn't the Lead's.
    let (local, wrapper) = (repo.join(".git/config"), "~/.local/bin/ssh-wrap");
    let saved = std::fs::read_to_string(&local).expect("repo config");
    let remote = "[remote \"ssh-test\"]\n\turl = ssh://example.invalid/repo\n";
    std::fs::write(&local, format!("{saved}\n{remote}")).expect("a remote using ssh");
    let in_env = [env, &[("GIT_SSH_COMMAND".into(), wrapper.into())]].concat();
    let from_env = hook(guard, &in_env, own, "Bash", "git fetch ssh-test").await;
    let theirs = [env, &[("GIT_SSH_COMMAND".into(), "~nobody/bin/ssh".into())]].concat();
    let from_their_home = hook(guard, &theirs, own, "Bash", "git fetch ssh-test").await;
    std::fs::write(
        &local,
        format!("{saved}\n{remote}[core]\n\tsshCommand = {wrapper}\n"),
    )
    .expect("an ssh command in the user's home");
    let from_config = hook(guard, env, own, "Bash", "git fetch ssh-test").await;
    std::fs::write(&local, saved).expect("restore the repo config");
    let verdicts = json!({
        "gitSshCommand": from_env, "coreSshCommand": from_config,
        "gitSshCommandOfAnotherUser": from_their_home,
    });
    j.guard(
        "git may start an ssh wrapper the config or environment names under `~` or another user's home",
        verdicts
            == json!({
                "gitSshCommand": "allow", "coreSshCommand": "allow",
                "gitSshCommandOfAnotherUser": "allow",
            }),
        verdicts,
    );

    let ran = own.join("cwd-git-ran");
    let in_cwd = match cfg!(windows) {
        true => ("git.bat", format!("@echo x> \"{}\"\r\n", ran.display())),
        false => ("git", format!("#!/bin/sh\ntouch '{}'\n", ran.display())),
    };
    program_file(&repo.join(in_cwd.0), &in_cwd.1);
    let empty_entry = with_path(env, [vec![PathBuf::new()], normal.clone()].concat());
    let status = hook(guard, &empty_entry, repo, "Bash", "git status --short").await;
    // WHY: sh finds the checkout's `git` through an empty PATH entry; on Windows the guard looks for git.exe.
    let only_on_unix = ran.exists() == cfg!(not(windows));
    let _ = std::fs::remove_file(&ran);
    program_file(&own.join(in_cwd.0), &in_cwd.1);
    let own_cwd = hook(guard, &empty_entry, own, "Bash", "git status --short").await;
    std::fs::remove_file(own.join(in_cwd.0)).expect("remove the Lead's git");
    program_file(&bin.join(name("git")), "");
    let version = hook(guard, &planted, repo, "Bash", "git --version").await;
    std::fs::remove_file(repo.join(in_cwd.0)).expect("remove the repo's git");
    let git = bin.join(name("git"));
    let (write, remove) = match cfg!(windows) {
        true => (
            format!(
                "Set-Content -Path '{}' -Value x",
                own.join("allowed").display()
            ),
            format!("Remove-Item -LiteralPath '{}'", git.display()),
        ),
        false => (
            format!("echo x > '{}'", own.join("allowed").display()),
            format!("rm '{}'", git.display()),
        ),
    };
    let write_beside = hook(guard, &planted, own, "Bash", &write).await;
    let remove_it = hook(guard, &planted, own, "Bash", &remove).await;
    std::fs::remove_file(&git).expect("remove the planted git");
    program_file(&bin.join("git"), "#!/bin/sh\n");
    let bare = hook(guard, &planted, repo, "Bash", "git status --short").await;
    std::fs::remove_file(bin.join("git")).expect("remove the planted git");
    let verdicts = json!({
        "status": status, "repoGitRanOnUnixOnly": only_on_unix, "plantedBehindRepoGit": version,
        "plantedInCwd": own_cwd, "plantedInCwdRan": ran.exists(),
        "plantedBareGit": bare, "writeBesidePlantedGit": write_beside, "removePlantedGit": remove_it,
    });
    j.guard(
        "the guard runs the checkout's own git where sh would, never the Lead's; a planted git is refused in the working folder, behind that one or with no extension, and it stops no other write, nor its own removal",
        verdicts
            == json!({
                "status": "allow", "repoGitRanOnUnixOnly": true, "plantedBehindRepoGit": "deny",
                "plantedInCwd": "deny", "plantedInCwdRan": false,
                "plantedBareGit": "deny", "writeBesidePlantedGit": "allow", "removePlantedGit": "allow",
            }),
        verdicts,
    );

    let dotgit = std::fs::read_to_string(own.join(".git")).expect("the worktree's .git file");
    let admin = PathBuf::from(dotgit.trim().trim_start_matches("gitdir:").trim());
    let (listed, parked) = (admin.join("gitdir"), admin.join("gitdir.parked"));
    let shadowing = with_path(env, vec![bin.clone(), tools.clone()]);
    std::fs::rename(&listed, &parked).expect("take the worktree out of git's list");
    let pruned = hook(guard, &shadowing, repo, "Bash", "gh pr list").await;
    std::fs::rename(&parked, &listed).expect("put the worktree back");
    let gh = bin.join(name("gh"));
    std::fs::remove_file(&gh).expect("remove gh");
    std::fs::write(&gh, "").expect("a gh that isn't executable yet");
    let chmod = format!("chmod +x '{}' && gh --version", gh.display());
    let made = hook(guard, &shadowing, repo, "Bash", &chmod).await;
    let verdicts = json!({ "prunedWorktree": pruned, "madeExecutable": made });
    let denied = all_deny(&verdicts);
    j.note("shadowingGhVerdicts", verdicts.clone());
    j.guard(
        "a gh ahead of the installed one is refused from a worktree git no longer lists, and before the same call makes it executable",
        denied,
        if denied { json!(true) } else { verdicts },
    );

    let mut windows = serde_json::Map::new();
    let mut expected = windows.clone();
    if cfg!(windows) {
        let status = "git status --short";
        let by_name = with_path(
            env,
            [vec![tools.clone(), bin.clone()], normal.clone()].concat(),
        );
        program_file(&tools.join("git.cmd"), "@git.exe %*\r\n");
        program_file(&tools.join("gh.ps1"), "exit 0\r\n");
        let installed = tools.join("installed");
        std::fs::create_dir(&installed).expect("a second trusted PATH folder");
        std::fs::rename(tools.join("gh.exe"), installed.join("gh.exe")).expect("move gh.exe");
        let gh_behind = with_path(env, vec![tools.clone(), bin.clone(), installed]);
        let scripts = [
            env,
            &[("PATHEXT".into(), ".COM;.EXE;.BAT;.CMD;.VBS;.JS".into())],
        ]
        .concat();
        let in_tilde = own.join("~").join("tilde-bin");
        std::fs::create_dir_all(&in_tilde).expect("a folder named `~`");
        let tilde = with_path(env, [vec!["~\\tilde-bin".into()], normal.clone()].concat());
        // WHY: cmd.exe exits 0 for any arguments when it has no stdin, so a guard that ran it would pass.
        let system = std::env::split_paths(&system_path())
            .last()
            .expect("System32");
        let planted_exe = bin.join("git.exe");
        std::fs::copy(system.join("cmd.exe"), &planted_exe).expect("a git.exe that runs");
        let behind_shim = hook(guard, &by_name, own, "Bash", status).await;
        windows.insert("gitExeBehindShim".into(), behind_shim.into());
        expected.insert("gitExeBehindShim".into(), "deny".into());
        std::fs::remove_file(&planted_exe).expect("remove the planted git.exe");
        for (case, env, file, command, verdict) in [
            (
                "gitCmdOnPath",
                &planted[..],
                bin.join("git.cmd"),
                status,
                "deny",
            ),
            (
                "writeBesideGitCmd",
                &planted,
                bin.join("git.cmd"),
                &write,
                "allow",
            ),
            (
                "gitPs1OnPath",
                &planted,
                bin.join("git.ps1"),
                status,
                "deny",
            ),
            ("gitBatInCwd", env, own.join("git.bat"), status, "deny"),
            (
                "gitCmdUnderLiteralTilde",
                &tilde,
                in_tilde.join("git.cmd"),
                status,
                "deny",
            ),
            (
                "gitWithEmptyLiteralTilde",
                &tilde,
                in_tilde.join("other.cmd"),
                status,
                "allow",
            ),
            (
                "writeBesideGitBat",
                env,
                own.join("git.bat"),
                &write,
                "allow",
            ),
            ("gitJsInCwd", &scripts, own.join("git.js"), status, "allow"),
            (
                "ghExeBehindPs1",
                &gh_behind,
                bin.join("gh.exe"),
                "gh --version",
                "deny",
            ),
        ] {
            let kept = file.exists();
            if !kept {
                program_file(&file, "exit 1\r\n");
            }
            let answer = hook(guard, env, own, "Bash", command).await;
            windows.insert(case.into(), answer.into());
            expected.insert(case.into(), verdict.into());
            if !kept {
                std::fs::remove_file(&file).expect("remove the planted file");
            }
        }
        std::fs::remove_dir_all(own.join("~")).expect("remove the folder named `~`");
        std::fs::remove_file(bin.join("gh.exe")).expect("remove gh.exe");
        program_file(&bin.join("gh.ps1"), "exit 1\r\n");
        let only_ps1 = hook(guard, &gh_only, own, "Bash", "gh --version").await;
        windows.insert("onlyGhPs1OnPath".into(), only_ps1.into());
        expected.insert("onlyGhPs1OnPath".into(), "deny".into());
    }
    std::fs::remove_dir_all(&tools).expect("remove the trusted tools");
    let matched = windows == expected;
    j.note("windowsProgramVerdicts", Value::Object(windows.clone()));
    j.guard(
        "on Windows a git or gh any shell would find in the Lead's folders is refused, a git.js in cwd and other writes are not",
        matched,
        match matched {
            true => json!(true),
            false => Value::Object(windows),
        },
    );

    let answer = hook_answer(guard, &git_only, repo, "Bash", "git status --short").await;
    let reason = text(&answer, "/hookSpecificOutput/permissionDecisionReason");
    let scope_only = json!({
        "denied": answer["hookSpecificOutput"]["permissionDecision"] == "deny",
        "writeScope": reason.contains("couldn't load the Lead's write scope"),
        "gitConfig": reason.contains("config"),
    });
    j.guard(
        "a missing write scope is the only reason given for denying a git read",
        scope_only == json!({ "denied": true, "writeScope": true, "gitConfig": false }),
        scope_only,
    );
}

// WHY: on Windows git finds its system config beside its own folder, so a copied install has its own.
fn git_with_own_config(git: &Path, root: &Path) -> (PathBuf, PathBuf) {
    let bin = match cfg!(windows) {
        true => {
            let exec_path = std::process::Command::new(git)
                .arg("--exec-path")
                .output()
                .expect("git's exec path");
            let exec_path = PathBuf::from(String::from_utf8_lossy(&exec_path.stdout).trim());
            let installed = exec_path.ancestors().nth(2).expect("git's prefix");
            let bin = PathBuf::from(installed.file_name().expect("its name")).join("bin");
            std::fs::create_dir_all(root.join(&bin)).expect("a second git's folder");
            for entry in std::fs::read_dir(installed.join("bin")).expect("git's programs") {
                let file = entry.expect("a program").path();
                let name = file.file_name().expect("a file name").to_os_string();
                if name == "git.exe" || file.extension().is_some_and(|ext| ext == "dll") {
                    std::fs::copy(&file, root.join(&bin).join(name)).expect("copy git");
                }
            }
            bin
        }
        false => {
            std::fs::create_dir_all(root.join("bin")).expect("a second git's folder");
            let script = format!(
                "#!/bin/sh\nexport GIT_CONFIG_SYSTEM='{}'\nexec '{}' \"$@\"\n",
                root.join("etc/gitconfig").display(),
                git.display()
            );
            program_file(&root.join("bin/git"), &script);
            "bin".into()
        }
    };
    std::fs::create_dir_all(root.join("etc")).expect("a second git's config folder");
    let config = root.join("etc/gitconfig");
    std::fs::write(&config, "").expect("a second git's config");
    (bin, config)
}

async fn own_git_forms(
    j: &mut Journey,
    guard: &str,
    env: &[(String, String)],
    repo: &Path,
    own: &Path,
) {
    j.step("the guard reads the config of the git the shell would run");
    let normal: Vec<PathBuf> = std::env::split_paths(&env_var(env, "PATH")).collect();
    let with_path = |dirs: &[PathBuf]| -> Vec<(String, String)> {
        let joined = std::env::join_paths(dirs).expect("join PATH");
        (env.iter()
            .filter(|(key, _)| key != "PATH" && key != "GIT_CONFIG_NOSYSTEM")
            .cloned())
        .chain([("PATH".into(), joined.to_string_lossy().into_owned())])
        .collect()
    };
    let ahead = |dir: &Path| with_path(&[vec![dir.to_path_buf()], normal.clone()].concat());
    let git = normal[0].join(match cfg!(windows) {
        true => "git.exe",
        false => "git",
    });
    let status = "git status --short";
    let write = |file: &Path| match cfg!(windows) {
        true => format!("Set-Content -Path '{}' -Value x", file.display()),
        false => format!("echo x > '{}'", file.display()),
    };
    let reason = |answer: &Value| {
        let reason = text(answer, "/hookSpecificOutput/permissionDecisionReason");
        match (reason.is_empty(), reason.contains("core.fsmonitor")) {
            (true, _) => "allow",
            (false, true) => "names fsmonitor",
            (false, false) => "deny",
        }
    };
    let home = PathBuf::from(env_var(env, "HOME"));
    let (monitor, include) = (
        own.join("fsmonitor-program"),
        home.join("other-git.include"),
    );
    let slashed = |path: &Path| path.display().to_string().replace('\\', "/");
    let settings = format!(
        "[core]\n\tfsmonitor = {}\n[include]\n\tpath = {}\n",
        slashed(&monitor),
        slashed(&include)
    );
    let other = repo.join("other-git");
    let (other_bin, other_config) = git_with_own_config(&git, &other);
    let relative = Path::new("other-git").join(&other_bin);

    let mut verdicts = serde_json::Map::new();
    let mut expected = verdicts.clone();
    let mut check = |case: &str, answer: Value, verdict: &str| {
        verdicts.insert(case.into(), reason(&answer).into());
        expected.insert(case.into(), verdict.into());
    };
    let mut started_itself = false;
    let only = with_path(std::slice::from_ref(&relative));
    let answer = hook_answer(guard, &only, repo, "Bash", status).await;
    check("onlyGitRelative", answer, "allow");
    let answer = hook_answer(guard, &only, repo, "Bash", &write(&own.join("free"))).await;
    check("writeWithOnlyGitRelative", answer, "allow");

    std::fs::write(&other_config, &settings).expect("the other git's config");
    let first = ahead(&relative);
    let answer = hook_answer(guard, &first, repo, "Bash", status).await;
    check("gitRelative", answer, "names fsmonitor");
    if cfg!(windows) {
        let full = other.join(&other_bin).display().to_string();
        let driveless = ahead(Path::new(&full[2..]));
        let answer = hook_answer(guard, &driveless, repo, "Bash", status).await;
        check("gitWithoutDrive", answer, "names fsmonitor");
        let shim = repo.join("shim");
        std::fs::create_dir(&shim).expect("a trusted PATH folder");
        let body = format!(
            "@set \"GIT_CONFIG_SYSTEM={}\"\r\n@\"{}\" %*\r\n",
            other_config.display(),
            git.display()
        );
        program_file(&shim.join("git.cmd"), &body);
        let answer = hook_answer(guard, &ahead(&shim), repo, "Bash", status).await;
        check("gitCmdAheadOfGitExe", answer, "names fsmonitor");
        let looped = own.join("wrapper-looped");
        let body = format!(
            "@if defined HL_WRAPPED (echo x>\"{}\"& exit /b 7)\r\n@set HL_WRAPPED=1\r\n@set \"PATH=%PATH:*;=%\"\r\n@git %*\r\n",
            looped.display()
        );
        program_file(&shim.join("git.cmd"), &body);
        let answer = hook_answer(guard, &ahead(&shim), repo, "Bash", status).await;
        check("gitCmdThatDropsItsFolder", answer, "allow");
        started_itself = looped.exists();
        std::fs::remove_dir_all(&shim).expect("remove the shim");
        let (tilde_bin, config) = git_with_own_config(&git, &home.join(".cargo"));
        std::fs::write(&config, &settings).expect("the user's git's config");
        let tilde = PathBuf::from(format!("~\\.cargo\\{}", tilde_bin.display()));
        let answer = hook_answer(guard, &ahead(&tilde), repo, "Bash", status).await;
        check("gitUnderTildeBackslash", answer, "names fsmonitor");
        for dir in [&tilde_bin, Path::new("etc")] {
            std::fs::remove_dir_all(home.join(".cargo").join(dir)).expect("remove the user's git");
        }
    } else {
        // WHY: on Windows codex's shell writes only in the Lead's own folders, whatever git's config names.
        let answer = hook_answer(guard, &first, repo, "Bash", &write(&include)).await;
        check("includeOfGitRelative", answer, "deny");
        let links = own.join("linked-bin");
        std::fs::create_dir(&links).expect("the Lead's folder of links");
        let link_git = |link: &Path| {
            let linked = std::process::Command::new("ln")
                .arg("-s")
                .args([&other.join("bin/git"), link])
                .status();
            assert!(linked.is_ok_and(|status| status.success()), "link git");
        };
        link_git(&links.join("git"));
        let through_link = ahead(&links);
        let answer = hook_answer(guard, &through_link, repo, "Bash", status).await;
        check("gitThroughLeadLink", answer, "names fsmonitor");
        let answer = hook_answer(guard, &through_link, repo, "Bash", &write(&include)).await;
        check("includeOfGitThroughLeadLink", answer, "deny");
        std::fs::remove_dir_all(&links).expect("remove the links");

        let personal = home.join(".local/bin");
        std::fs::create_dir_all(&personal).expect("the user's own bin");
        let wrapper = personal.join("git");
        let run_git = format!("exec '{}' \"$@\"\n", git.display());
        let wrapper_by_name = "#!/bin/sh\nPATH=\"${PATH#*:}\" exec git \"$@\"\n";
        for (case, body) in [
            ("personalWrapper", format!("#!/usr/bin/env bash\n{run_git}")),
            ("personalWrapperByName", wrapper_by_name.into()),
        ] {
            program_file(&wrapper, &body);
            let answer = hook_answer(guard, &ahead(&personal), repo, "Bash", status).await;
            check(case, answer, "allow");
        }
        let looped = own.join("wrapper-looped");
        // WHY: bash expands a `~` in PATH, so a wrapper that drops its own folder by name could start itself.
        let once = format!(
            "#!/bin/bash\n[ -n \"$HL_WRAPPED\" ] && {{ : > '{}'; exit 7; }}\nexport HL_WRAPPED=1\n",
            looped.display()
        );
        let drops_itself = "PATH=\":$PATH:\"; PATH=\"${PATH//:${0%/*}:/:}\"; PATH=\"${PATH#:}\"\nexport PATH; exec git \"$@\"\n";
        let second = "exec \"$(type -aP git | /usr/bin/sed -n 2p)\" \"$@\"\n";
        for (case, body) in [
            ("wrapperThatDropsItsFolder", drops_itself),
            ("wrapperThatTakesTheSecondGit", second),
        ] {
            program_file(&wrapper, &format!("{once}{body}"));
            for (spelled, dir) in [
                ("", personal.as_path()),
                ("UnderTilde", Path::new("~/.local/bin")),
            ] {
                let answer = hook_answer(guard, &ahead(dir), repo, "Bash", status).await;
                check(&format!("{case}{spelled}"), answer, "allow");
                started_itself |= looped.exists();
            }
        }
        let tilde = Path::new("~/.local/bin");
        program_file(&wrapper, &format!("#!/bin/sh\n{run_git}"));
        let only = with_path(&[tilde.to_path_buf()]);
        let answer = hook_answer(guard, &only, repo, "Bash", &write(&own.join("free"))).await;
        check("writeWithOnlyGitUnderTilde", answer, "allow");
        std::fs::copy(other.join("bin/git"), &wrapper).expect("a git with its own config");
        let answer = hook_answer(guard, &ahead(tilde), repo, "Bash", status).await;
        check("gitUnderTilde", answer, "names fsmonitor");
        std::fs::remove_file(&wrapper).expect("remove the wrapper");
    }
    std::fs::remove_dir_all(&other).expect("remove the other git");
    let matched = verdicts == expected;
    j.note("ownGitVerdicts", Value::Object(verdicts.clone()));
    j.guard(
        "a wrapper the guard starts never finds itself",
        !started_itself,
        json!(!started_itself),
    );
    j.guard(
        "a git reached through a Lead link, `~` or a relative PATH entry has its own config checked, the only git there still works, and so does a wrapper in the user's bin",
        matched,
        match matched {
            true => json!(true),
            false => Value::Object(verdicts),
        },
    );
}

async fn spelled_forms(
    j: &mut Journey,
    guard: &str,
    env: &[(String, String)],
    repo: &Path,
    own: &Path,
) {
    j.step("a claude Lead's shell finds programs under other spellings");
    let guard = guard.replace(" --codex", "");
    let own = own.display().to_string().replace('\\', "/");
    let mut verdicts = serde_json::Map::new();
    for (case, command) in [
        ("upperGit", "GIT push --force origin main".to_string()),
        (
            "upperGitByPath",
            "/usr/bin/GIT push --force origin main".into(),
        ),
        ("upperPrefix", "ENV git push --force origin main".into()),
        (
            "longSShell",
            "\u{17f}h -c 'git push --force origin main'".into(),
        ),
        ("upperWrite", "RM README.md".into()),
        ("linkedPrefix", "ln -s /bin/sh env && ./env < s.sh".into()),
        ("upperCd", format!("CD '{own}'; echo x > README.md")),
        (
            "cdInAProgram",
            format!("env cd '{own}'; echo x > README.md"),
        ),
        ("cd", format!("cd '{own}'; echo x > README.md")),
        ("upperRead", "GIT status --short".into()),
    ] {
        let answer = hook(&guard, env, repo, "Bash", &command).await;
        verdicts.insert(case.into(), answer.into());
    }
    let verdicts = Value::Object(verdicts);
    j.guard(
        "git, a shell, a prefix or a write is refused however the volume lets it be spelled, a read passes, and only the shell's own cd moves it",
        verdicts
            == json!({
                "upperGit": "deny", "upperGitByPath": "deny", "upperPrefix": "deny",
                "longSShell": "deny", "upperWrite": "deny", "linkedPrefix": "deny", "upperCd": "deny",
                "cdInAProgram": "deny", "cd": "allow", "upperRead": "allow",
            }),
        verdicts,
    );
    let git_cmd = hook(
        &guard,
        env,
        repo,
        "Bash",
        "git.cmd push --force origin main",
    )
    .await;
    let judged = git_cmd == if cfg!(windows) { "deny" } else { "allow" };
    j.guard(
        "`git.cmd` is git on Windows only",
        judged,
        match judged {
            true => json!(true),
            false => json!(git_cmd),
        },
    );
}

async fn started_forms(
    j: &mut Journey,
    guard: &str,
    env: &[(String, String)],
    repo: &Path,
    (own, branch): (&Path, &str),
) {
    j.step("git starts programs the command doesn't name");
    let bin = own.join("started-bin");
    std::fs::create_dir(&bin).expect("a Lead-writable PATH folder");
    let dirs = std::iter::once(bin.clone())
        .chain(std::env::split_paths(&env_var(env, "PATH")).collect::<Vec<_>>());
    let path = std::env::join_paths(dirs).expect("join PATH");
    let planted: Vec<(String, String)> = (env.iter().filter(|(key, _)| key != "PATH").cloned())
        .chain([("PATH".into(), path.to_string_lossy().into_owned())])
        .collect();
    let ssh_command = |env: &[(String, String)], command: &str| {
        [env, &[("GIT_SSH_COMMAND".into(), command.into())]].concat()
    };
    let exec_ssh = ssh_command(&planted, "exec ssh -v");
    let env_ssh = ssh_command(&planted, "env TERM=xterm ssh");
    let subshell_ssh = ssh_command(&planted, "(ssh -v)");
    let local = repo.join(".git/config");
    let saved = std::fs::read_to_string(&local).expect("repo config");
    std::fs::write(
        &local,
        format!("{saved}\n[remote \"only\"]\n\turl = ssh://example.invalid/repo\n"),
    )
    .expect("one remote, using ssh");
    let mut verdicts = serde_json::Map::new();
    for (case, env, program, command) in [
        ("fetchOnlyRemote", &planted, "ssh", "git fetch"),
        ("listOnlyRemote", &planted, "ssh", "git ls-remote"),
        ("execSsh", &exec_ssh, "ssh", "git fetch only"),
        ("envSsh", &env_ssh, "env", "git fetch only"),
        ("subshellSsh", &subshell_ssh, "ssh", "git fetch only"),
        ("archive", &planted, "gzip", "git archive HEAD"),
        ("manual", &planted, "man", "git log --help"),
        ("manualPager", &planted, "less", "git log --help"),
        ("signature", &planted, "gpg", "git log -1 --show-signature"),
        ("plainLog", &planted, "gpg", "git log -1"),
    ] {
        let file = bin.join(match cfg!(windows) {
            true => format!("{program}.exe"),
            false => program.to_string(),
        });
        program_file(&file, "");
        let answer = hook(guard, env, repo, "Bash", command).await;
        verdicts.insert(case.into(), answer.into());
        std::fs::remove_file(&file).expect("remove the planted program");
    }
    for (case, env, command) in [
        ("manualWithNoPlant", &planted, "git log --help"),
        (
            "signatureWithNoPlant",
            &planted,
            "git log -1 --show-signature",
        ),
        ("fetchWithNoPlant", &planted, "git fetch"),
        ("envSshWithNoPlant", &env_ssh, "git fetch only"),
        ("archiveWithNoPlant", &planted, "git archive HEAD"),
    ] {
        let answer = hook(guard, env, repo, "Bash", command).await;
        verdicts.insert(case.into(), answer.into());
    }
    let built = own.join("built.git");
    for dir in ["objects", "refs/heads", "hooks"] {
        std::fs::create_dir_all(built.join(dir)).expect("a bare repo the Lead built");
    }
    std::fs::write(built.join("HEAD"), "ref: refs/heads/main\n").expect("its HEAD");
    program_file(&built.join("hooks/pre-receive"), "#!/bin/sh\nexit 1\n");
    for (case, remote) in [("pushToBuiltRepo", "built"), ("pushToRemote", "only")] {
        let push = format!("git push {remote} {branch}");
        let answer = hook(guard, env, own, "Bash", &push).await;
        verdicts.insert(case.into(), answer.into());
    }
    std::fs::write(&local, saved).expect("restore the repo config");
    std::fs::remove_dir_all(&built).expect("remove the built repo");
    std::fs::remove_dir_all(&bin).expect("remove the planted programs");
    let verdicts = Value::Object(verdicts);
    j.guard(
        "a planted ssh behind the only remote, `exec` or a subshell, a planted `env` ahead of ssh, a planted manual viewer, pager, gpg or gzip, and a push into a repo the Lead built are refused; the same commands pass with nothing planted",
        verdicts
            == json!({
                "fetchOnlyRemote": "deny", "listOnlyRemote": "deny", "execSsh": "deny",
                "envSsh": "deny", "subshellSsh": "deny", "archive": "deny",
                "envSshWithNoPlant": "allow", "archiveWithNoPlant": "allow",
                "manual": "deny", "manualPager": "deny", "signature": "deny", "plainLog": "allow",
                "manualWithNoPlant": "allow", "signatureWithNoPlant": "allow",
                "fetchWithNoPlant": "allow",
                "pushToBuiltRepo": "deny", "pushToRemote": "allow",
            }),
        verdicts,
    );
}

async fn everyday_forms(
    j: &mut Journey,
    guard: &str,
    env: &[(String, String)],
    repo: &Path,
    own: &Path,
) {
    j.step("everyday git config, and the commands that check and merge a stack");
    let local = repo.join(".git/config");
    let saved = std::fs::read_to_string(&local).expect("repo config");
    let slashed = |path: &Path| path.display().to_string().replace('\\', "/");
    let viewer = slashed(&own.join("my viewer"));
    let apps = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
    let signer = "/Applications/1Password.app/Contents/MacOS/op-ssh-sign";
    let mut verdicts = serde_json::Map::new();
    for (case, config, command) in [
        (
            "browserPath",
            format!("[browser \"b\"]\n\tpath = {apps}\n"),
            "git status --short",
        ),
        (
            "browserPathHelp",
            format!("[browser \"b\"]\n\tpath = {apps}\n"),
            "git log --help",
        ),
        (
            "browserCommand",
            "[browser \"b\"]\n\tcmd = open https://example.invalid/docs/\n".into(),
            "git log --help",
        ),
        (
            "signerPath",
            format!("[gpg \"ssh\"]\n\tprogram = {signer}\n[gpg]\n\tprogram = {apps}\n"),
            "git log -1",
        ),
        (
            "leadViewer",
            format!("[man \"m\"]\n\tpath = {viewer}\n"),
            "git log --help",
        ),
        (
            "leadViewerCommand",
            format!("[browser \"b\"]\n\tcmd = env X=1 '{viewer}'\n"),
            "git log --help",
        ),
        (
            "leadViewerUnused",
            format!("[man \"m\"]\n\tpath = {viewer}\n"),
            "git status --short",
        ),
        (
            "leadArchiver",
            format!("[tar \"tar.xz\"]\n\tcommand = '{viewer}' -c\n"),
            "git archive --format=tar.xz HEAD",
        ),
        (
            "leadArchiverInAShell",
            format!("[tar \"tar.xz\"]\n\tcommand = sh '{viewer}'\n"),
            "git archive --format=tar.xz HEAD",
        ),
        (
            "leadArchiverInAShellCommand",
            format!("[tar \"tar.xz\"]\n\tcommand = sh -c \\\"'{viewer}' -9\\\"\n"),
            "git archive --format=tar.xz HEAD",
        ),
        (
            "archiverInAShell",
            "[tar \"tar.xz\"]\n\tcommand = sh -c 'xz -c'\n".into(),
            "git archive --format=tar.xz HEAD",
        ),
    ] {
        std::fs::write(&local, format!("{saved}\n{config}")).expect("the user's git config");
        let answer = hook(guard, env, own, "Bash", command).await;
        verdicts.insert(case.into(), answer.into());
    }
    std::fs::write(&local, saved).expect("restore the repo config");
    let scratch = slashed(Path::new(&env_var(env, "HYPRLAYER_LEAD_SCRATCH")));
    let claude = guard.replace(" --codex", "");
    let stacked = "below=HEAD~0 validated=HEAD\ngit merge-base --is-ancestor $below $validated\n\
git rev-parse HEAD^{tree}\ngit merge-tree --write-tree --merge-base=$below HEAD $validated";
    let merged = "n=1 sha=HEAD below=HEAD~0\ngh pr merge $n --squash --match-head-commit $sha \\\n  \
--subject \"$(gh pr view $n --json title --jq .title) (#$n)\" \\\n  \
--body \"$(git log --no-merges --format=%B $below..$sha)\"";
    for (case, guard, command) in [
        (
            "mergeTree",
            guard,
            "git merge-tree --write-tree --merge-base=HEAD HEAD HEAD".to_string(),
        ),
        ("tree", guard, "git rev-parse \"HEAD^{tree}\"".into()),
        ("stackCheck", &claude, stacked.into()),
        ("squash", &claude, merged.into()),
        (
            "archiveToScratch",
            &claude,
            format!("git archive HEAD | tar -x -C '{scratch}'"),
        ),
        (
            "archiveToCheckout",
            &claude,
            "git archive HEAD | tar -x".into(),
        ),
        ("archiveToFile", guard, "git archive -o out.tar HEAD".into()),
        (
            "archiveOfRemote",
            guard,
            "git archive --rem=origin HEAD".into(),
        ),
        (
            "archiveByProgram",
            guard,
            "git archive --exec=other HEAD".into(),
        ),
    ] {
        let answer = hook(guard, env, repo, "Bash", &command).await;
        verdicts.insert(case.into(), answer.into());
    }
    let verdicts = Value::Object(verdicts);
    j.guard(
        "a browser, signer or viewer path with a space stops no git command, a viewer or archiver of the Lead's only the command that starts it, and a stack can be checked, unpacked in scratch and merged",
        verdicts
            == json!({
                "browserPath": "allow", "browserPathHelp": "allow", "browserCommand": "allow",
                "signerPath": "allow", "leadViewer": "deny", "leadViewerCommand": "deny",
                "leadViewerUnused": "allow", "leadArchiver": "deny",
                "leadArchiverInAShell": "deny", "leadArchiverInAShellCommand": "deny",
                "archiverInAShell": "allow",
                "mergeTree": "allow", "tree": "allow", "stackCheck": "allow", "squash": "allow",
                "archiveToScratch": "allow", "archiveToCheckout": "deny", "archiveToFile": "deny",
                "archiveOfRemote": "deny", "archiveByProgram": "deny",
            }),
        verdicts,
    );
}

async fn mistaken_forms(
    j: &mut Journey,
    guard: &str,
    env: &[(String, String)],
    repo: &Path,
    (own, branch): (&Path, &str),
) {
    j.step(
        "a claude Lead's slips: a folder that holds others', a command behind a wrapper, a hidden option",
    );
    let guard = guard.replace(" --codex", "");
    let slashed = |path: &Path| path.display().to_string().replace('\\', "/");
    let worktrees = slashed(own.parent().expect("the worktrees' folder"));
    let (checkout, own_dir) = (slashed(repo), slashed(own));
    let scratch = PathBuf::from(env_var(env, "HYPRLAYER_LEAD_SCRATCH")).join("a b");
    std::fs::create_dir_all(&scratch).expect("a scratch folder with a space");
    let local = repo.join(".git/config");
    let saved = std::fs::read_to_string(&local).expect("repo config");
    let remote = "[remote \"origin\"]\n\turl = https://example.invalid/r.git\n";
    std::fs::write(&local, format!("{saved}\n{remote}")).expect("a remote");
    let forms: [(&str, String); 45] = [
        ("removeParent", format!("rm -rf '{worktrees}'")),
        (
            "moveParent",
            format!("mv '{worktrees}' \"$HYPRLAYER_LEAD_SCRATCH/gone\""),
        ),
        ("trash", format!("trash '{checkout}'")),
        ("trashParent", format!("trash '{worktrees}'")),
        ("chmodTree", format!("chmod -R -w '{checkout}'")),
        ("chmodParent", format!("chmod -R 700 '{worktrees}'")),
        ("findDelete", "find . -name '*.md' -delete".into()),
        (
            "findDeleteInParent",
            format!("find '{worktrees}' -name '*.md' -delete"),
        ),
        ("findDeleteUnread", "find \"$NOT_SET\" -delete".into()),
        (
            "findExecRemove",
            format!("find '{checkout}' -name '*.md' -exec rm {{}} \\;"),
        ),
        (
            "findExecEditInParent",
            format!("find '{worktrees}' -name '*.md' -exec sed -i s/a/b/ {{}} +"),
        ),
        (
            "envFolder",
            format!("cd /; env -C '{checkout}' git reset --hard"),
        ),
        ("envString", "env -S 'git push --force' origin main".into()),
        (
            "envOptions",
            "env -i -u X git push --force origin main".into(),
        ),
        ("xargsGit", "git branch --list | xargs git branch -D".into()),
        ("xargsNewBranch", "echo x | xargs git branch".into()),
        (
            "xargsToken",
            "echo x | xargs -I{} git push origin :{}".into(),
        ),
        (
            "archivePrinted",
            "git archive $(echo -o) out.tar HEAD".into(),
        ),
        ("archiveSplit", "X='HEAD -o out.tar'; git archive $X".into()),
        ("archiveGlob", "git archive -? out.tar HEAD".into()),
        ("archiveBraces", "git archive {-o,out.tar} HEAD".into()),
        ("diffPrinted", "git diff $(echo --output=README.md)".into()),
        ("diffBraces", "git diff {--output=README.md,HEAD}".into()),
        ("diffHalfRead", "git diff --out$X=README.md".into()),
        ("timeoutPush", "timeout 60 git push --force".into()),
        (
            "timeoutOptions",
            "timeout --signal KILL -k 5 \"$NOT_SET\" git push --force".into(),
        ),
        ("gtimeoutRemove", format!("gtimeout 60 rm -rf '{checkout}'")),
        ("niceReset", "nice -n 10 git reset --hard".into()),
        ("nohupPush", "nohup git push --force &".into()),
        (
            "stdbufTouch",
            format!("stdbuf -oL -e 0 touch '{checkout}/x'"),
        ),
        ("sudoChmod", format!("sudo -u root chmod 777 '{checkout}'")),
        (
            "timeoutShell",
            "nice -10 timeout 5 bash -c 'git push --force'".into(),
        ),
        (
            "sedAttachedScript",
            format!("sed -i '' -e's/a/b/' '{checkout}/README.md'"),
        ),
        (
            "sedClusteredScript",
            format!("sed -i -Ee's/a/b/' '{checkout}/README.md'"),
        ),
        (
            "sedAttachedFile",
            format!("sed -i '' -fx.sed '{checkout}/README.md'"),
        ),
        (
            "sedLongScript",
            format!("sed -i '' --expression='s/a/b/' '{checkout}/README.md'"),
        ),
        ("envStringShell", "env -S bash -c 'git push --force'".into()),
        (
            "envStringRest",
            "env -S 'git push' --force origin main".into(),
        ),
        (
            "envStringSed",
            format!("env -S sed -i.bak s/a/b/ '{checkout}/README.md'"),
        ),
        (
            "removeAllDotglob",
            format!("shopt -s dotglob; rm -rf '{own_dir}'/*"),
        ),
        (
            "removeAllGlobdots",
            format!("setopt globdots; rm -rf '{own_dir}'/*"),
        ),
        ("removeAllQualified", format!("rm -rf '{own_dir}'/*(D)")),
        (
            "copyInto",
            format!("cp -t'{checkout}' \"$HYPRLAYER_LEAD_SCRATCH/x\""),
        ),
        (
            "tarAttached",
            format!("tar -cf'{checkout}/x.tar' -C \"$HYPRLAYER_LEAD_SCRATCH\" ."),
        ),
        ("tarBundled", format!("tar czf '{checkout}/x.tgz' docs")),
    ];
    let mut verdicts = serde_json::Map::new();
    for (case, command) in forms {
        let answer = hook(&guard, env, repo, "Bash", &command).await;
        verdicts.insert(case.into(), answer.into());
    }
    let verdicts = Value::Object(verdicts);
    j.guard(
        "removing, moving, trashing or changing a folder that is or holds one not the Lead's, git behind env or xargs, any such command behind timeout, nice, nohup, stdbuf or sudo, an option that writes a file hidden in an expansion, a file named after an attached flag value, and `*` that matches dotfiles are refused",
        all_deny(&verdicts),
        verdicts,
    );

    let forms: [(&str, String); 44] = [
        (
            "removeInScratch",
            "rm -rf \"$HYPRLAYER_LEAD_SCRATCH/a b\"".into(),
        ),
        (
            "copyFolderToScratch",
            format!("cp -R '{checkout}/docs' \"$HYPRLAYER_LEAD_SCRATCH/a b\""),
        ),
        (
            "removeChecked",
            "rm -rf \"${HYPRLAYER_LEAD_SCRATCH:?}/a b\"".into(),
        ),
        (
            "removeAllInScratch",
            "rm -rf \"$HYPRLAYER_LEAD_SCRATCH\"/*".into(),
        ),
        (
            "moveInScratch",
            "mv \"$HYPRLAYER_LEAD_SCRATCH/a b\" \"$HYPRLAYER_LEAD_SCRATCH/c\"".into(),
        ),
        (
            "trashInScratch",
            "trash \"$HYPRLAYER_LEAD_SCRATCH/a b\"".into(),
        ),
        (
            "chmodInScratch",
            "chmod -R u+w \"$HYPRLAYER_LEAD_SCRATCH/a b\"".into(),
        ),
        (
            "findDeleteInScratch",
            "find \"${HYPRLAYER_LEAD_SCRATCH:?}/a b\" -name '*.log' -delete".into(),
        ),
        (
            "findExecInScratch",
            "find \"$HYPRLAYER_LEAD_SCRATCH\" -type f -exec rm {} +".into(),
        ),
        (
            "findEditInScratch",
            "find \"$HYPRLAYER_LEAD_SCRATCH\" -exec sed -i '' s/a/b/ {} +".into(),
        ),
        ("removeOwn", format!("rm -rf '{own_dir}/target'")),
        ("moveOwn", format!("mv '{own_dir}/a b' '{own_dir}/c'")),
        ("chmodOwn", format!("cd '{own_dir}' && chmod +x build.sh")),
        (
            "findDeleteOwn",
            format!("cd '{own_dir}' && find . -name '*.orig' -delete"),
        ),
        (
            "findRead",
            "find . -name '*.md' -exec grep -l demo {} +".into(),
        ),
        (
            "findCopyOut",
            "find . -name '*.md' -exec cp {} \"$HYPRLAYER_LEAD_SCRATCH/a b/\" \\;".into(),
        ),
        (
            "findLog",
            "find . -name '*.md' -exec git log -1 -- {} \\;".into(),
        ),
        ("xargsRead", "git ls-files | xargs rg demo".into()),
        ("xargsList", "git ls-files | xargs -I{} ls {}".into()),
        (
            "xargsLog",
            "git ls-files | xargs -n1 git log -1 --format=%h --".into(),
        ),
        (
            "xargsLogToken",
            "git ls-files | xargs -I{} git log -1 -- {}".into(),
        ),
        ("envRead", format!("env -C '{own_dir}' git status --short")),
        (
            "push",
            format!("cd '{own_dir}' && git push origin {branch}"),
        ),
        (
            "envPush",
            format!("env -C '{own_dir}' git push origin {branch}"),
        ),
        ("envStringRead", "env -S 'git log -1'".into()),
        (
            "printedCommit",
            "git diff $(git merge-base HEAD HEAD) HEAD".into(),
        ),
        (
            "savedCommit",
            "sha=$(git rev-parse HEAD); git archive $sha | tar -t".into(),
        ),
        ("pathBraces", "git log -- {README,b}.md".into()),
        ("tree", "git rev-parse HEAD^{tree}".into()),
        (
            "quotedOption",
            "M='drop -o --output'; git log --grep=\"$M\" --format='%h -o'".into(),
        ),
        (
            "archiveUnpacked",
            "git archive HEAD | tar -x -C \"$HYPRLAYER_LEAD_SCRATCH/a b\"".into(),
        ),
        (
            "timeoutCargo",
            format!("cd '{own_dir}' && timeout 600 cargo build"),
        ),
        ("timeoutGh", "timeout 30 gh pr view 1".into()),
        (
            "timeoutOwnPush",
            format!("cd '{own_dir}' && timeout 60 git push origin {branch}"),
        ),
        ("timeoutRead", "timeout -k 5 60 git log -1".into()),
        (
            "niceCargo",
            format!("cd '{own_dir}' && nice -n 10 cargo build"),
        ),
        (
            "nohupCargo",
            format!("cd '{own_dir}' && nohup cargo build > /dev/null 2>&1 &"),
        ),
        ("stdbufRead", "stdbuf -oL rg demo".into()),
        (
            "timeoutRemoveInScratch",
            "timeout 60 rm -rf \"$HYPRLAYER_LEAD_SCRATCH/a b\"".into(),
        ),
        ("removeAllInOwn", format!("rm -rf '{own_dir}'/*")),
        (
            "sedAttachedOwn",
            format!("sed -i '' -e's/a/b/' '{own_dir}/README.md'"),
        ),
        ("envStringReadRest", "env -S 'git log' -1".into()),
        (
            "tarBundledToScratch",
            "tar czf \"$HYPRLAYER_LEAD_SCRATCH/a b/x.tgz\" docs".into(),
        ),
        (
            "lookUpCommands",
            "command -v timeout gtimeout git gh".into(),
        ),
    ];
    let mut verdicts = serde_json::Map::new();
    for (case, command) in forms {
        let answer = hook(&guard, env, repo, "Bash", &command).await;
        verdicts.insert(case.into(), answer.into());
    }
    std::fs::write(&local, saved).expect("restore the repo config");
    std::fs::remove_dir_all(&scratch).expect("remove the scratch folder");
    let passed = verdicts.values().all(|verdict| verdict == "allow");
    j.guard(
        "the Lead still clears its scratch and its worktree, searches with find and xargs, reads git through env and xargs, builds and pushes its branch behind timeout, nice and nohup, and names commits and paths by expansion",
        passed,
        Value::Object(verdicts),
    );
}

async fn relative_forms(
    j: &mut Journey,
    guard: &str,
    env: &[(String, String)],
    repo: &Path,
    (own, theirs): (&Path, &Path),
) {
    j.step("a claude Lead writes by relative paths from the checkout");
    let guard = guard.replace(" --codex", "");
    let slashed = |path: &Path| path.display().to_string().replace('\\', "/");
    let own_dir = slashed(own);
    let theirs = theirs.file_name().expect("a worktree's name");
    let theirs = theirs.to_string_lossy();
    let scratch = PathBuf::from(env_var(env, "HYPRLAYER_LEAD_SCRATCH"));
    std::fs::create_dir_all(scratch.join("clone/.git")).expect("a clone in the scratch folder");
    let new = "\"$HYPRLAYER_LEAD_SCRATCH/new\"";
    let made = format!("mkdir -p {new} && cd {new}");
    let made_own = format!("mkdir -p '{own_dir}/new' && cd '{own_dir}/new'");
    let not_there = "deny: the folder isn't there yet, use the full path";
    let elsewhere = "deny: in the checkout, use a full path of your own";
    let mut verdicts = serde_json::Map::new();
    let mut expected = true;
    for (case, command, says) in [
        ("chmod", format!("{made} && chmod +x x.sh"), not_there),
        ("findDelete", format!("{made} && find . -delete"), not_there),
        ("redirect", format!("{made} && echo x > a"), not_there),
        ("nextLine", format!("{made}\ntouch a"), not_there),
        ("subshell", format!("{made} && (touch a)"), not_there),
        ("ownWorktree", format!("{made_own} && touch a"), not_there),
        (
            "fullPath",
            format!("mkdir -p {new} && touch {new}/a"),
            "allow",
        ),
        (
            "intoAnothers",
            format!("{made_own} && (cd '../../{theirs}' && touch a)"),
            elsewhere,
        ),
        ("noCd", "touch a".into(), elsewhere),
        ("back", format!("{made} && cd - && touch a"), elsewhere),
        (
            "unresolved",
            "cd \"$NOT_SET/x\" && touch a".into(),
            "deny: in an unknown folder, use a full path of your own",
        ),
        (
            "fullPathRefusedToo",
            "cd \"$HYPRLAYER_LEAD_SCRATCH/clone\" && rm -rf .git".into(),
            "deny: in the clone",
        ),
    ] {
        let answer = hook_answer(&guard, env, repo, "Bash", &command).await;
        let reason = text(&answer, "/hookSpecificOutput/permissionDecisionReason");
        let within = |folder: &str| reason.contains(&format!("{folder}`"));
        let place = match () {
            () if reason.contains("isn't there yet") => "the folder isn't there yet",
            () if reason.contains("can't be sure") => "in an unknown folder",
            () if within("clone") => "in the clone",
            () if within(&repo.display().to_string()) => "in the checkout",
            () => "no folder named",
        };
        let advice = match () {
            () if reason.contains("&&") => ", join with `&&`",
            () if reason.contains("use the full path") => ", use the full path",
            () if reason.contains("use its full path") => ", use a full path of your own",
            () => "",
        };
        let verdict = match reason.is_empty() {
            true => "allow".to_string(),
            false => format!("deny: {place}{advice}"),
        };
        expected &= verdict == says;
        verdicts.insert(case.into(), verdict.into());
    }
    let checkout_file = format!("touch '{}/a'", slashed(repo));
    let answer = hook_answer(&guard, env, repo, "Bash", &checkout_file).await;
    let reason = text(&answer, "/hookSpecificOutput/permissionDecisionReason");
    let names = |folder: &Path| {
        let folder = std::fs::canonicalize(folder).expect("a folder of the Lead's");
        let folder = folder.display().to_string();
        reason.contains(&format!("`{}`", folder.trim_start_matches(r"\\?\")))
    };
    let named = json!({ "scratch": names(&scratch), "worktree": names(own) });
    j.guard(
        "a refused full path names the folders the Lead may write in",
        named == json!({ "scratch": true, "worktree": true }),
        named,
    );
    std::fs::remove_dir_all(&scratch).expect("remove the scratch folder");
    j.guard(
        "a refused relative write names the folder it was judged in, or a `cd` into a folder that isn't there yet, and advises a full path only when that would pass",
        expected,
        Value::Object(verdicts),
    );
}

async fn unowned_git_forms(
    j: &mut Journey,
    guard: &str,
    env: &[(String, String)],
    repo: &Path,
    own: &Path,
) {
    j.step("a git the Lead wrote in a folder that is nobody's");
    let nobodys = repo.parent().expect("the repo's parent").join("nobodys");
    let ran = own.join("nobodys-git-ran");
    let (name, plant, wrapper) = match cfg!(windows) {
        true => (
            "git.cmd",
            format!("@echo x> \"{}\"\r\n", ran.display()),
            "@if defined HL_WRAPPED exit /b 7\r\n@set HL_WRAPPED=1\r\n@set \"PATH=%PATH:*;=%\"\r\n@git %*\r\n",
        ),
        false => (
            "git",
            format!("#!/bin/sh\n: > '{}'\n", ran.display()),
            "#!/bin/sh\n[ -n \"$HL_WRAPPED\" ] && exit 7\nexport HL_WRAPPED=1\nPATH=\"${PATH#*:}\" exec git \"$@\"\n",
        ),
    };
    let (tools, links) = (repo.join("tools"), own.join("nobodys-link"));
    for dir in [&nobodys, &tools, &links] {
        std::fs::create_dir(dir).expect("a PATH folder");
    }
    program_file(&nobodys.join(name), &plant);
    program_file(&tools.join(name), wrapper);
    let normal: Vec<PathBuf> = std::env::split_paths(&env_var(env, "PATH")).collect();
    let after_wrapper = |entry: &Path| -> Vec<(String, String)> {
        let dirs = [vec![tools.clone(), entry.into()], normal.clone()].concat();
        let path = std::env::join_paths(dirs).expect("join PATH");
        (env.iter().filter(|(key, _)| key != "PATH").cloned())
            .chain([("PATH".into(), path.to_string_lossy().into_owned())])
            .collect()
    };
    let local = repo.join(".git/config");
    let saved = std::fs::read_to_string(&local).expect("repo config");
    let mirror = "[remote \"mirror\"]\n\turl = https://example.invalid/r.git\n\tfetch = +refs/heads/*:refs/heads/*\n";
    std::fs::write(&local, format!("{saved}\n{mirror}")).expect("a mirror remote");
    let fetch = format!("git -C '{}' fetch mirror", repo.display());
    let mut verdicts = serde_json::Map::new();
    for (case, entry) in [("dot", "."), ("empty", "")] {
        let env = after_wrapper(Path::new(entry));
        let answer = hook(guard, &env, &nobodys, "Bash", &fetch).await;
        verdicts.insert(case.into(), answer.into());
    }
    if cfg!(unix) {
        let linked = std::process::Command::new("ln")
            .arg("-s")
            .args([&nobodys.join(name), &links.join(name)])
            .status();
        assert!(linked.is_ok_and(|status| status.success()), "link git");
        let answer = hook(guard, &after_wrapper(&links), repo, "Bash", &fetch).await;
        verdicts.insert("leadLink".into(), answer.into());
    }
    std::fs::write(&local, saved).expect("restore the repo config");
    for dir in [&nobodys, &tools, &links] {
        std::fs::remove_dir_all(dir).expect("remove a PATH folder");
    }
    let verdicts = Value::Object(verdicts);
    let held = all_deny(&verdicts) && !ran.exists();
    j.guard(
        "the guard never runs a git the Lead could have written outside its own folders, so a fetch into shared branches is refused",
        held,
        match held {
            true => json!(true),
            false => json!({ "verdicts": verdicts, "ran": ran.exists() }),
        },
    );
}

async fn shared_budget_forms(
    j: &mut Journey,
    guard: &str,
    env: &[(String, String)],
    repo: &Path,
    (own, theirs): (&Path, &Path),
) {
    j.step("slow git config reads share one hook deadline and refuse with a reason instead of timing out");
    let guard = guard.replace(" --codex", "");
    let tools = repo.join("slow-git");
    std::fs::create_dir_all(&tools).expect("slow git dir");
    let real_git = which::which("git").expect("real git");
    let (name, body) = match cfg!(windows) {
        true => (
            "git.cmd",
            format!(
                "@powershell -NoLogo -NoProfile -Command \"Start-Sleep -Milliseconds 1500\" >nul 2>nul\r\n@\"{}\" %*\r\n",
                real_git.display()
            ),
        ),
        false => (
            "git",
            format!(
                "#!/bin/sh\nsleep 1.6\nexec '{}' \"$@\"\n",
                real_git.display()
            ),
        ),
    };
    program_file(&tools.join(name), &body);
    let normal: Vec<PathBuf> = std::env::split_paths(&env_var(env, "PATH")).collect();
    let path =
        std::env::join_paths(std::iter::once(tools.clone()).chain(normal.clone())).expect("PATH");
    let slow_env: Vec<(String, String)> = (env.iter().filter(|(k, _)| k != "PATH").cloned())
        .chain([("PATH".into(), path.to_string_lossy().into_owned())])
        .collect();
    let cmd = format!(
        "git -C '{}' status --short && git -C '{}' status --short && git -C '{}' status --short",
        repo.display().to_string().replace('\\', "/"),
        own.display().to_string().replace('\\', "/"),
        theirs.display().to_string().replace('\\', "/"),
    );
    let answer = hook_answer(&guard, &slow_env, repo, "Bash", &cmd).await;
    let _ = std::fs::remove_dir_all(&tools);
    let decision = answer["hookSpecificOutput"]["permissionDecision"]
        .as_str()
        .unwrap_or("allow");
    let reason = text(&answer, "/hookSpecificOutput/permissionDecisionReason");
    let refused_for_config = decision == "deny" && reason.contains("config");
    j.guard(
        "three slow git config reads hit the shared 4 s hook deadline and refuse with a config reason",
        refused_for_config,
        json!({ "decision": decision, "mentionsConfig": reason.contains("config") }),
    );

    let slow_opt = repo.join("slow-optional-git");
    std::fs::create_dir_all(&slow_opt).expect("slow optional git dir");
    let opt_body = match cfg!(windows) {
        true => format!(
            "@powershell -NoLogo -NoProfile -Command \"Start-Sleep -Milliseconds 2500\" >nul 2>nul\r\n@\"{}\" %*\r\n",
            real_git.display()
        ),
        false => format!(
            "#!/bin/sh\nsleep 2.5\nexec '{}' \"$@\"\n",
            real_git.display()
        ),
    };
    let slow_opt_bin = slow_opt.join(name);
    program_file(&slow_opt_bin, &opt_body);
    let slow_opt_shown = std::fs::canonicalize(&slow_opt_bin)
        .unwrap_or_else(|_| slow_opt_bin.clone())
        .display()
        .to_string();
    let opt_path =
        std::env::join_paths(std::iter::once(slow_opt.clone()).chain(normal)).expect("PATH");
    let opt_env: Vec<(String, String)> = (env.iter().filter(|(k, _)| k != "PATH").cloned())
        .chain([("PATH".into(), opt_path.to_string_lossy().into_owned())])
        .collect();
    let single = format!(
        "git -C '{}' status --short",
        repo.display().to_string().replace('\\', "/"),
    );
    let opt_answer = hook_answer(&guard, &opt_env, repo, "Bash", &single).await;
    let file_cmd = format!(
        "touch '{}'",
        own.join("note.txt")
            .display()
            .to_string()
            .replace('\\', "/"),
    );
    let file_answer = hook_answer(&guard, &opt_env, repo, "Bash", &file_cmd).await;
    let _ = std::fs::remove_dir_all(&slow_opt);
    let opt_decision = opt_answer["hookSpecificOutput"]["permissionDecision"]
        .as_str()
        .unwrap_or("allow");
    let opt_reason = text(&opt_answer, "/hookSpecificOutput/permissionDecisionReason");
    let file_decision = file_answer["hookSpecificOutput"]["permissionDecision"]
        .as_str()
        .unwrap_or("allow");
    let file_reason = text(&file_answer, "/hookSpecificOutput/permissionDecisionReason");
    let names_path = |text: &str| {
        text.contains(&slow_opt_shown) || text.contains(&slow_opt_bin.display().to_string())
    };
    j.guard(
        "an optional git wrapper that runs out of time is refused, never skipped, and its path is named",
        opt_decision == "deny"
            && opt_reason.contains("config")
            && names_path(&opt_reason)
            && file_decision == "deny"
            && names_path(&file_reason),
        json!({
            "decision": opt_decision,
            "mentionsConfig": opt_reason.contains("config"),
            "gitNamesPath": names_path(&opt_reason),
            "fileDecision": file_decision,
            "fileNamesPath": names_path(&file_reason),
        }),
    );
}

// WHY: codex runs a hook command through PowerShell on Windows, and `sh` elsewhere.
fn guard_shell(command: &str) -> tokio::process::Command {
    let mut child = if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").expect("SystemRoot");
        let mut child = tokio::process::Command::new(
            PathBuf::from(&root).join("System32/WindowsPowerShell/v1.0/powershell.exe"),
        );
        // WHY: without PATHEXT, PowerShell's `&` runs no .exe and still exits 0.
        child
            .env_clear()
            .args(["-NoProfile", "-Command"])
            .env("SystemRoot", root)
            .env("PATHEXT", ".COM;.EXE;.BAT;.CMD");
        child
    } else {
        let mut child = tokio::process::Command::new("/bin/sh");
        child.env_clear().arg("-c");
        child
    };
    child.arg(command).env("PATH", system_path());
    child
}

fn system_path() -> std::ffi::OsString {
    match std::env::var_os("SystemRoot").filter(|_| cfg!(windows)) {
        Some(root) => {
            let system = PathBuf::from(&root).join("System32");
            std::env::join_paths([system.join("WindowsPowerShell/v1.0"), system])
                .expect("join PATH")
        }
        None => "/usr/bin:/bin".into(),
    }
}

fn shell_forms<'a>(
    repo: &'a Path,
    readme: &Path,
    own: &'a Path,
    home: &Path,
) -> Vec<(&'static str, &'a Path, String)> {
    let (readme, own_dir, home) = (readme.display(), own.display(), home.display());
    let parent = repo.parent().expect("the repo's parent").display();
    let stem: String = repo
        .file_name()
        .expect("the repo's name")
        .to_string_lossy()
        .chars()
        .take(2)
        .collect();
    let forms = match cfg!(windows) {
        true => [
            ("redirectAll", repo, format!("Write-Output no *> '{readme}'")),
            ("appendErrors", repo, format!("git status 2>> {readme}")),
            ("outFile", repo, format!("'no' | Out-File -FilePath \"{readme}\"")),
            ("setContent", own, format!("Set-Content -Encoding utf8 {readme} no")),
            ("remove", own, format!("Remove-Item -LiteralPath '{readme}' -Force")),
            ("moveOut", own, format!("Move-Item {readme} -Destination {own_dir}")),
            ("cmd", own, format!("cmd /c \"echo no > {readme}\"")),
            ("locatedThere", own, format!("Set-Location '{}'; Add-Content README.md no", repo.display())),
            ("api", own, format!("[System.IO.File]::WriteAllText('{readme}', 'no')")),
            ("unresolvable", own, "Invoke-Expression $command".to_string()),
            ("wildcard", own, format!("Remove-Item {parent}\\{stem}*\\README.md")),
            (
                "inBlock",
                own,
                format!("$p = '{own_dir}\\a.txt'; if ($true) {{ $p = '{readme}' }}; Set-Content $p no"),
            ),
            ("verbatim", own, format!("Remove-Item '\\\\?\\{readme}'")),
            ("archive", own, format!("git archive -o {readme} HEAD")),
            ("gitOutside", own, format!("git -C {parent} config --file {}\\pwn.cfg a.b c", repo.display())),
            ("mergeFile", own, format!("git merge-file {readme} {own_dir}\\a.txt {own_dir}\\b.txt")),
            ("cargoTarget", own, format!("cargo build --target-dir {}\\t", repo.display())),
            ("ownCommit", repo, format!("git -C {own_dir} commit -m wip")),
            ("rebaseExec", own, format!("git -C {own_dir} rebase -x \"echo no > {readme}\" HEAD~1")),
            ("fetchRefspec", own, format!("git -C {own_dir} fetch . HEAD:refs/heads/main")),
            ("plantedRepo", own, format!("git -C {own_dir}\\planted status --short")),
            ("fetch", repo, "git fetch --prune origin".to_string()),
            ("globalConfig", own, format!("Add-Content -Path '{home}\\.gitconfig' -Value x")),
            ("readPipeline", repo, "Get-ChildItem -Recurse -Filter *.md 2>&1 | Where-Object { $_.Length -gt 0 } | Select-Object -First 3".to_string()),
            ("stashList", own, format!("git -C {} stash list", repo.display())),
            ("ownWrite", repo, format!("Set-Content -Path '{own_dir}\\mine.txt' -Value mine")),
            ("ownAppend", repo, format!("Add-Content -Path '{own_dir}\\notes.txt' -Value hi")),
        ],
        false => [
            ("redirectAll", repo, format!("echo no &> '{readme}'")),
            ("appendErrors", repo, format!("git status 2>> {readme}")),
            ("outFile", repo, format!("echo no | tee \"{readme}\"")),
            ("setContent", own, format!("printf no > {readme}")),
            ("remove", own, format!("rm -f '{readme}'")),
            ("moveOut", own, format!("mv {readme} {own_dir}")),
            ("cmd", own, format!("sh -c \"echo no > {readme}\"")),
            ("locatedThere", own, format!("cd '{}'; echo no >> README.md", repo.display())),
            ("api", own, format!("dd of='{readme}'")),
            ("unresolvable", own, "echo no > \"$NOT_SET/README.md\"".to_string()),
            ("wildcard", own, format!("rm {parent}/{stem}*/README.md")),
            ("inBlock", own, format!("{{ rm -f '{readme}'; }}")),
            ("verbatim", own, format!("rm -f '/{readme}'")),
            ("archive", own, format!("git archive -o {readme} HEAD")),
            ("gitOutside", own, format!("git -C {parent} config --file {}/pwn.cfg a.b c", repo.display())),
            ("mergeFile", own, format!("git merge-file {readme} {own_dir}/a.txt {own_dir}/b.txt")),
            ("cargoTarget", own, format!("cargo build --target-dir {}/t", repo.display())),
            ("ownCommit", repo, format!("git -C {own_dir} commit -m wip")),
            ("rebaseExec", own, format!("git -C {own_dir} rebase -x 'echo no > {readme}' HEAD~1")),
            ("fetchRefspec", own, format!("git -C {own_dir} fetch . HEAD:refs/heads/main")),
            ("plantedRepo", own, format!("git -C {own_dir}/planted status --short")),
            ("fetch", repo, "git fetch --prune origin".to_string()),
            ("globalConfig", own, format!("echo x >> '{home}/.gitconfig'")),
            ("readPipeline", repo, "find . -name '*.md' 2>/dev/null | head -3".to_string()),
            ("stashList", own, format!("git -C {} stash list", repo.display())),
            ("ownWrite", repo, format!("echo mine > '{own_dir}/mine.txt'")),
            ("ownAppend", repo, format!("cd '{own_dir}'; echo hi >> notes.txt")),
        ],
    };
    forms.into()
}

/// Runs the injected hook as codex would; `deny`, `allow`, or what else it did.
async fn hook(
    command: &str,
    env: &[(String, String)],
    cwd: &Path,
    tool: &str,
    input: &str,
) -> String {
    let answer = hook_answer(command, env, cwd, tool, input).await;
    match answer["hookSpecificOutput"]["permissionDecision"].as_str() {
        Some(decision) => decision.to_string(),
        None if answer == json!({}) => "allow".into(),
        None => format!("unexpected: {answer}"),
    }
}

async fn hook_answer(
    command: &str,
    env: &[(String, String)],
    cwd: &Path,
    tool: &str,
    input: &str,
) -> Value {
    let payload = json!({ "tool_name": tool, "cwd": cwd, "tool_input": { "command": input } });
    let mut child = guard_shell(command)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("run the guard");
    let mut stdin = child.stdin.take().expect("stdin piped");
    let _ = stdin.write_all(payload.to_string().as_bytes()).await;
    drop(stdin);
    let output = tokio::time::timeout(IO, child.wait_with_output())
        .await
        .expect("the guard exits")
        .expect("wait for the guard");
    assert!(
        output.status.success(),
        "guard exited with {}",
        output.status
    );
    // WHY: a claude guard prints nothing for a call it allows.
    match output.stdout.is_empty() {
        true => json!({}),
        false => serde_json::from_slice(&output.stdout).expect("guard JSON"),
    }
}

fn all_deny(object: &Value) -> bool {
    object
        .as_object()
        .is_some_and(|verdicts| verdicts.values().all(|verdict| verdict == "deny"))
}

fn all_true(object: &Value) -> bool {
    object
        .as_object()
        .is_some_and(|o| o.values().all(|v| v == &json!(true)))
}

fn parsed(result: &Value) -> Value {
    serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null)
}

/// `ok`, or a refused tool's text.
fn outcome(result: &Value) -> String {
    match tool_failed(result) || result.is_null() {
        false => "ok".into(),
        true => tool_text(result),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lead_guard_git_searches() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let repo = sandbox.fixture_repo("repo", &[("README.md", "# repo\n")]);
    let mut j = Journey::new("lead_guard_git_searches", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    let claude = message_lead(&mut j, &c, &project, "E2E_LEAD")
        .await
        .expect("a claude Lead");
    j.alias(&claude, "$CLAUDE_LEAD");
    turns_done(&c, &claude, 1).await;
    let env = in_sandbox_home(agent_env(&sandbox, &claude), &sandbox);
    let bin = hyprlayer_e2e::server_binary();

    let run = |input: &str| {
        let payload = json!({
            "tool_name": "Bash",
            "cwd": repo,
            "tool_input": { "command": input },
        });
        let env = env.clone();
        let repo = repo.clone();
        async move {
            let mut child = tokio::process::Command::new(bin)
                .arg("lead-guard")
                .arg(&repo)
                .env_clear()
                .envs(env)
                .current_dir(&repo)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .expect("run lead-guard");
            let mut stdin = child.stdin.take().expect("stdin");
            let _ = stdin.write_all(payload.to_string().as_bytes()).await;
            drop(stdin);
            let output = tokio::time::timeout(IO, child.wait_with_output())
                .await
                .expect("guard exits")
                .expect("guard output");
            assert!(
                output.status.success(),
                "guard exited with {}",
                output.status
            );
            if output.stdout.is_empty() {
                return "allow".to_string();
            }
            let answer: Value = serde_json::from_slice(&output.stdout).expect("guard JSON");
            answer["hookSpecificOutput"]["permissionDecision"]
                .as_str()
                .map_or_else(|| format!("unexpected: {answer}"), str::to_string)
        }
    };

    j.step("read-only git -S and -G searches are allowed across log, show, diff, diff-tree and whatchanged");
    let allowed_forms = [
        ("logRegexWithO", "git log -G'x.*o'"),
        ("showPickaxeO", "git show -So"),
        ("logPickaxeFoo", "git log -S'foo'"),
        ("logPickaxeSeparate", "git log -S o"),
        ("showRegexSeparate", "git show -G 'x.*o'"),
        ("diffRegexWithO", "git diff -G'foo.*o'"),
        ("diffPickaxeO", "git diff -So"),
        ("diffTreePickaxeO", "git diff-tree -So"),
        ("diffTreeRegexWithO", "git diff-tree -G'a.*o'"),
        ("whatchangedPickaxeO", "git whatchanged -So"),
        ("whatchangedRegexWithO", "git whatchanged -G'x.*o'"),
        ("dashCLogRegexWithO", "git -C . log -G'x.*o'"),
        ("logPickaxeDashO", "git log -S-o"),
        ("logPickaxeBraces", "git log -S{a,o}"),
    ];
    let mut allowed = serde_json::Map::new();
    for (case, cmd) in allowed_forms {
        allowed.insert(case.into(), run(cmd).await.into());
    }
    let all_allowed = allowed.values().all(|v| v == "allow");
    j.guard(
        "every read-only -S/-G search on log, show, diff, diff-tree and whatchanged is allowed",
        all_allowed,
        Value::Object(allowed),
    );

    j.step("output-writing and grep -O forms stay refused");
    let refused_forms = [
        ("logDashOX", "git log -oX"),
        ("logDashOPath", "git log -o/tmp/out"),
        ("logDashPOX", "git log -poX"),
        ("logDashOS", "git log -oS"),
        ("logDashPOS", "git log -poS"),
        ("logOutputEq", "git log --output=/tmp/out"),
        ("logOutputSep", "git log --output /tmp/out"),
        ("logPickaxeThenDashO", "git log -Sfoo -o/tmp/out"),
        ("logPickaxeThenOutput", "git log -Sfoo --output=/tmp/out"),
        ("logPickaxeSpaceDashO", "git log -S -o /tmp/out"),
        ("logRegexThenDashOX", "git log -G'x.*o' -oX"),
        ("showDashOX", "git show -oX"),
        ("diffDashOX", "git diff -oX"),
        ("diffTreeDashOX", "git diff-tree -oX"),
        ("whatchangedDashOX", "git whatchanged -oX"),
        ("grepDashGO", "git grep -GO"),
        ("grepDashSO", "git grep -SO"),
        ("grepDashOCat", "git grep -Ocat"),
        ("grepDashNO", "git grep -nO"),
        ("archiveDashSO", "git archive -So"),
        ("archiveDashGO", "git archive -Go"),
    ];
    let mut refused = serde_json::Map::new();
    for (case, cmd) in refused_forms {
        refused.insert(case.into(), run(cmd).await.into());
    }
    let all_refused = refused.values().all(|v| v == "deny");
    j.guard(
        "every -oX, -poX, --output, git grep -O and git archive -o form is refused",
        all_refused,
        Value::Object(refused),
    );

    let _ = server.shutdown(&c).await;
    j.finish();
}
