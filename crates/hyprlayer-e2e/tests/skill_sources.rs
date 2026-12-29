//! Skill roots and installs, end to end. Hermetic: sources are local `file://`
//! repos and skills.sh is a canned in-process HTTP server, so unlike
//! `agent_files`' bundle commands nothing here reaches the network.
//!
//! Every guard is independent of where the CLI puts bundle links under
//! `CLAUDE_CONFIG_DIR`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hyprlayer_core::models::{SkillScope, SkillTarget};
use hyprlayer_core::skill_sources::SkillSourceInput;
use hyprlayer_core::skill_sources::skills_sh::{SkillsShTopic, SkillsShView};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::symlinks::{remove_symlink, symlink};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, text};
use hyprlayer_proto::WireError;
use hyprlayer_server::client::RpcClient;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const LINK_BASE: &str = "https://github.com/code/skill-src";
const BOTH: [SkillTarget; 2] = [SkillTarget::Claude, SkillTarget::Agents];

#[test]
fn skill_sources() {
    std::thread::Builder::new()
        .name("skill_sources".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime")
                .block_on(skill_sources_run());
        })
        .expect("spawn skill_sources thread")
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e));
}

async fn skill_sources_run() {
    let mut sandbox = Sandbox::new();
    let claude_config = sandbox.root.join("claude-config");
    sandbox.set_env("CLAUDE_CONFIG_DIR", claude_config.clone());
    sandbox.set_env(
        "HYPRLAYER_SKILLS_GIT_BASE",
        format!("file://{}", sandbox.home.display()),
    );
    let (api_addr, api_requests, official_mode) = skills_sh_stub().await;
    sandbox.set_env("HYPRLAYER_SKILLS_API_URL", format!("http://{api_addr}"));
    let repo = sandbox.fixture_repo("app", &[("README.md", "# app\n")]);
    let src = skill_source(&sandbox);
    let mut j = Journey::new("skill_sources", &sandbox);
    j.alias(claude_config.display().to_string(), "$CLAUDE_CONFIG_DIR");
    let skill_store = sandbox
        .cli_config()
        .parent()
        .expect("CLI config dir")
        .join("skills");
    j.alias(skill_store.display().to_string(), "$SKILL_STORE");
    let staging = sandbox.app_data.join("skill-staging");
    j.alias(staging.display().to_string(), "$STAGING");
    let head = sandbox.git(&src, &["rev-parse", "HEAD"]);
    j.alias(head.clone(), "$HEAD");
    let global_lock = skill_store.with_file_name("skills.lock");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;

    j.step("read model");
    let store = repo.join(".agents/hyprlayer/skills");
    write_skill(&store.join("sibling"), "sibling");
    for (parent, target) in [
        (".claude/skills", "../../.agents/hyprlayer/skills/sibling"),
        (".agents/skills", "../hyprlayer/skills/sibling"),
    ] {
        let parent = repo.join(parent);
        std::fs::create_dir_all(&parent).expect("create a link parent");
        symlink(target, parent.join("sibling")).expect("link the sibling");
    }
    write_skill(
        &sandbox.home.join(".agents/skills/agents-only"),
        "agents-only",
    );
    let agents_only_dir = sandbox.home.join(".agents/skills/agents-only");
    std::fs::create_dir_all(agents_only_dir.join("refs")).expect("create refs");
    std::fs::write(agents_only_dir.join("refs/notes.md"), "notes\n").expect("write notes");
    std::fs::write(agents_only_dir.join("data.bin"), [0u8, 1, 2]).expect("write a binary");
    std::fs::write(sandbox.home.join("outside.txt"), "outside\n").expect("write outside");
    symlink(
        sandbox.home.join("outside.txt"),
        agents_only_dir.join("escape.txt"),
    )
    .expect("link outside the skill");
    write_skill(&claude_config.join("skills/ccd-probe"), "ccd-probe");
    write_skill(
        &sandbox.home.join(".claude/skills/home-probe"),
        "home-probe",
    );

    let files = j
        .call(
            &client,
            Request::ListSkillFiles {
                project_path: Some(project.clone()),
            },
        )
        .await
        .expect("list_skill_files");
    let agent_skills = j
        .call(
            &client,
            Request::AgentSkills {
                project_path: Some(project.clone()),
            },
        )
        .await
        .expect("agent_skills");

    let sibling = rows_named(&files, "sibling");
    let sibling_row = sibling.first().copied();
    j.guard(
        "a sibling store reached by two links lists once",
        sibling.len() == 1
            && sibling_row.is_some_and(|r| {
                strings(r, "/targets") == ["claude", "agents"]
                    && r.pointer("/installed") == Some(&Value::Bool(true))
                    && text(r, "/source") == "project"
                    && std::path::Path::new(&text(r, "/path"))
                        .ends_with(hyprlayer_e2e::native(".claude/skills/sibling/SKILL.md"))
            }),
        json!({
            "rows": sibling.len(),
            "targets": sibling_row.map(|r| strings(r, "/targets")),
            "installed": sibling_row.and_then(|r| r.pointer("/installed")),
            "source": sibling_row.map(|r| text(r, "/source")),
            "path": sibling_row.map(|r| text(r, "/path")),
        }),
    );

    let agents_only = rows_named(&files, "agents-only");
    let agents_only_row = agents_only.first().copied();
    let read = j
        .call(
            &client,
            Request::ReadSkillFile {
                project_path: Some(project.clone()),
                path: agents_only_row
                    .map(|r| text(r, "/path"))
                    .unwrap_or_default(),
            },
        )
        .await;
    j.guard(
        "an .agents-only skill is listed and readable",
        agents_only.len() == 1
            && agents_only_row.is_some_and(|r| {
                strings(r, "/targets") == ["agents"]
                    && text(r, "/source") == "user"
                    && r.pointer("/installed") == Some(&Value::Bool(false))
            })
            && read
                .as_ref()
                .is_ok_and(|v| text(v, "").starts_with("---\nname: agents-only")),
        json!({
            "rows": agents_only.len(),
            "targets": agents_only_row.map(|r| strings(r, "/targets")),
            "source": agents_only_row.map(|r| text(r, "/source")),
            "installed": agents_only_row.and_then(|r| r.pointer("/installed")),
            "path": agents_only_row.map(|r| text(r, "/path")),
            "read_ok": read.is_ok(),
        }),
    );

    let skill_path = agents_only_row
        .map(|r| text(r, "/path"))
        .unwrap_or_default();
    let mut assets = Vec::new();
    for rel in [
        "refs/notes.md",
        "data.bin",
        "escape.txt",
        "../ccd-probe/SKILL.md",
    ] {
        let got = j
            .call(
                &client,
                Request::ReadSkillAsset {
                    project_path: Some(project.clone()),
                    skill_path: skill_path.clone(),
                    rel_path: rel.into(),
                },
            )
            .await;
        assets.push((
            rel,
            got.map(|v| v.pointer("/text").cloned()).map_err(|e| e.code),
        ));
    }
    let outcome = |rel: &str| {
        assets
            .iter()
            .find(|(r, _)| *r == rel)
            .map(|(_, got)| got.clone())
    };
    j.guard(
        "a bundled file reads as text, a binary as none, and nothing outside the folder",
        outcome("refs/notes.md") == Some(Ok(Some(json!("notes\n"))))
            && outcome("data.bin") == Some(Ok(Some(Value::Null)))
            && outcome("escape.txt") == Some(Err("invalid_path".into()))
            && outcome("../ccd-probe/SKILL.md") == Some(Err("invalid_path".into())),
        json!(
            assets
                .iter()
                .map(|(rel, got)| json!({ "rel": rel, "result": match got {
                Ok(text) => json!({ "text": text }),
                Err(code) => json!({ "error": code }),
            } }))
                .collect::<Vec<_>>()
        ),
    );

    let ccd = rows_named(&files, "ccd-probe");
    let ccd_row = ccd.first().copied();
    let home_in_files = !rows_named(&files, "home-probe").is_empty();
    let home_in_agent_skills = !rows_named(&agent_skills, "home-probe").is_empty();
    let ccd_in_agent_skills = !rows_named(&agent_skills, "ccd-probe").is_empty();
    j.guard(
        "Claude's user root follows CLAUDE_CONFIG_DIR",
        ccd.len() == 1
            && ccd_row.is_some_and(|r| {
                strings(r, "/targets") == ["claude"] && text(r, "/source") == "user"
            })
            && ccd_in_agent_skills
            && !home_in_files
            && !home_in_agent_skills,
        json!({
            "ccd_probe": ccd_row.map(|r| json!({
                "targets": strings(r, "/targets"),
                "source": text(r, "/source"),
                "path": text(r, "/path"),
            })),
            "ccd_probe_in_agent_skills": ccd_in_agent_skills,
            "home_probe_in_files": home_in_files,
            "home_probe_in_agent_skills": home_in_agent_skills,
        }),
    );

    let view = create_workstream(&mut j, &client, &project, "Skill roots").await;
    let commands = j
        .call(
            &client,
            Request::ListSlashCommands {
                id: text(&view, "/item/id"),
            },
        )
        .await
        .expect("list_slash_commands");
    let has_command = |name: &str| !rows_named(&commands, name).is_empty();
    j.guard(
        "slash commands follow CLAUDE_CONFIG_DIR",
        has_command("ccd-probe") && !has_command("home-probe"),
        json!({
            "ccd_probe": has_command("ccd-probe"),
            "home_probe": has_command("home-probe"),
        }),
    );

    j.step("preview from a GitHub link");
    let demo = preview(&mut j, &client, &project, "tree/main/skills/demo")
        .await
        .expect("preview demo");
    j.alias(text(&demo, "/token"), "$TOKEN_DEMO");
    let demo_hash = text(&demo, "/hash");
    let files_of = |v: &Value| -> Vec<String> {
        v.pointer("/files")
            .and_then(Value::as_array)
            .map(|all| all.iter().map(|f| text(f, "/relPath")).collect())
            .unwrap_or_default()
    };
    let run_sh = demo
        .pointer("/files")
        .and_then(Value::as_array)
        .and_then(|all| all.iter().find(|f| text(f, "/relPath") == "scripts/run.sh"));
    j.guard(
        "a GitHub link previews its skill, instructions, files and trust flags",
        text(&demo, "/name") == "demo"
            && text(&demo, "/repo") == "code/skill-src"
            && text(&demo, "/path") == "skills/demo"
            && text(&demo, "/ref") == "main"
            && text(&demo, "/commit") == head
            && text(&demo, "/fetchedFrom")
                == format!("file://{}/code/skill-src", sandbox.home.display())
            && files_of(&demo) == ["SKILL.md", "refs/notes.md", "scripts/run.sh"]
            && run_sh.is_some_and(|f| {
                f.pointer("/executable") == Some(&Value::Bool(true))
                    && f.pointer("/script") == Some(&Value::Bool(true))
            })
            && demo.pointer("/flags")
                == Some(&json!({ "scripts": true, "executables": true, "bashAllowed": true }))
            && demo.pointer("/conflicts") == Some(&json!([]))
            && text(&demo, "/instructions").trim() == "Demo body.",
        json!({
            "name": text(&demo, "/name"),
            "instructions": text(&demo, "/instructions"),
            "repo": text(&demo, "/repo"),
            "path": text(&demo, "/path"),
            "ref": text(&demo, "/ref"),
            "commit_is_head": text(&demo, "/commit") == head,
            "fetchedFrom": text(&demo, "/fetchedFrom"),
            "files": demo.pointer("/files"),
            "flags": demo.pointer("/flags"),
            "conflicts": demo.pointer("/conflicts"),
            "hash": demo_hash,
        }),
    );
    let filtered = eventually(Duration::from_secs(5), || {
        sandbox.server_log().contains("--filter=blob:none")
    })
    .await;
    j.guard(
        "the filtered fetch path ran",
        filtered,
        json!({ "log_has_filter": filtered }),
    );

    j.step("every link form resolves the same skill");
    let mut forms = Vec::new();
    for (label, url, want_ref) in [
        (
            "blob",
            format!("{LINK_BASE}/blob/main/skills/demo/SKILL.md"),
            "main",
        ),
        (
            "shorthand",
            "code/skill-src@main/skills/demo".to_string(),
            "main",
        ),
        (
            "slashed branch",
            format!("{LINK_BASE}/tree/release/v2/skills/demo"),
            "release/v2",
        ),
        ("tag", format!("{LINK_BASE}/tree/v1/skills/demo"), "v1"),
        (
            "dot git",
            format!("{LINK_BASE}.git/tree/main/skills/demo"),
            "main",
        ),
        (
            "trailing slash",
            format!("{LINK_BASE}/tree/main/skills/demo/"),
            "main",
        ),
        (
            "pathless shorthand",
            "code/skill-src/skills/demo".to_string(),
            "main",
        ),
        (
            "no scheme",
            "github.com/code/skill-src/tree/main/skills/demo".to_string(),
            "main",
        ),
        (
            "no scheme, www",
            "www.github.com/code/skill-src/tree/main/skills/demo".to_string(),
            "main",
        ),
    ] {
        let got = j
            .call(&client, preview_request(&project, &url))
            .await
            .expect("preview a link form");
        j.alias(text(&got, "/token"), format!("$TOKEN_FORM_{}", forms.len()));
        let ok = text(&got, "/hash") == demo_hash
            && text(&got, "/ref") == want_ref
            && text(&got, "/path") == "skills/demo";
        forms.push((label, ok));
    }
    j.guard(
        "blob, shorthand, slashed-branch, tag, .git, slash and scheme-less forms agree",
        forms.iter().all(|(_, ok)| *ok),
        json!(
            forms
                .iter()
                .map(|(label, ok)| json!({ "form": label, "same_hash_and_ref": ok }))
                .collect::<Vec<_>>()
        ),
    );
    let mut refusals = Vec::new();
    for (label, url, want) in [
        (
            "no path, several skills",
            LINK_BASE.to_string(),
            "skill_not_found_in_source",
        ),
        (
            "dotdot segment",
            format!("{LINK_BASE}/tree/main/skills/../x"),
            "skill_source_invalid",
        ),
        (
            "other host",
            "https://gitlab.com/a/b".to_string(),
            "skill_source_invalid",
        ),
        (
            "ssh form",
            "git@github.com:code/skill-src.git".to_string(),
            "skill_source_invalid",
        ),
        (
            "backslash",
            format!("{LINK_BASE}/tree/main/skills\\demo"),
            "skill_source_invalid",
        ),
        (
            "empty segment",
            format!("{LINK_BASE}/tree/main//demo"),
            "skill_source_invalid",
        ),
        (
            "leading slash",
            "/code/skill-src".to_string(),
            "skill_source_invalid",
        ),
        (
            "empty owner",
            "https://github.com//skill-src".to_string(),
            "skill_source_invalid",
        ),
        (
            "unknown subpage",
            format!("{LINK_BASE}/issues/1"),
            "skill_source_invalid",
        ),
        (
            "dead repo",
            "https://github.com/code/missing".to_string(),
            "skill_fetch_failed",
        ),
        (
            "unknown ref",
            format!("{LINK_BASE}/tree/nope/skills/demo"),
            "skill_fetch_failed",
        ),
        (
            "invalid name",
            format!("{LINK_BASE}/tree/main/skills/bad"),
            "skill_name_invalid",
        ),
    ] {
        let code = j
            .call(&client, preview_request(&project, &url))
            .await
            .err()
            .map(|e| e.code);
        refusals.push((label, code.clone(), code.as_deref() == Some(want)));
    }
    j.guard(
        "malformed, dead and invalid links are refused with their codes",
        refusals.iter().all(|(_, _, ok)| *ok),
        json!(
            refusals
                .iter()
                .map(|(label, code, ok)| json!({ "link": label, "code": code, "as_expected": ok }))
                .collect::<Vec<_>>()
        ),
    );

    j.step("install global for both targets");
    let report = j
        .call(
            &client,
            install_request(&project, &text(&demo, "/token"), SkillScope::Global, &BOTH),
        )
        .await
        .expect("install demo globally");
    let report_steps: Vec<Value> = report
        .pointer("/steps")
        .and_then(Value::as_array)
        .map(|all| {
            all.iter()
                .map(|s| json!({ "kind": s.pointer("/kind"), "target": s.pointer("/target"), "status": s.pointer("/status") }))
                .collect()
        })
        .unwrap_or_default();
    let store_demo = skill_store.join("demo");
    let want_link = json!(store_demo);
    let claude_links = sandbox.listing(&claude_config.join("skills"));
    let agents_links = sandbox.listing(&sandbox.home.join(".agents/skills"));
    // windows: a file has no executable bit to keep
    #[cfg(unix)]
    {
        let mode = std::fs::metadata(store_demo.join("scripts/run.sh"))
            .map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()))
            .unwrap_or(0);
        assert_ne!(mode & 0o111, 0, "the store keeps run.sh executable");
    }
    let store_files =
        ["SKILL.md", "refs/notes.md", "scripts/run.sh"].map(|f| store_demo.join(f).is_file());
    let token_dir = staging.join(text(&demo, "/token"));
    let claimed_dir = staging.join(format!(".claimed-{}", text(&demo, "/token")));
    let reused = install_with(
        &client,
        &project,
        &text(&demo, "/token"),
        SkillScope::Global,
        &BOTH,
    )
    .await;
    let listed = j
        .call(&client, Request::ListSkillFiles { project_path: None })
        .await
        .expect("list global skills");
    let global_row = rows_named(&listed, "demo").first().copied().cloned();
    j.guard(
        "a global install stores once and links both targets",
        claude_links.pointer("/demo") == Some(&want_link)
            && agents_links.pointer("/demo") == Some(&want_link)
            && store_demo.join("SKILL.md").is_file()
            && store_demo.join("refs/notes.md").is_file()
            && !store_demo.join("link").exists()
            && !token_dir.exists()
            && !claimed_dir.exists(),
        json!({
            "claude_link": claude_links.pointer("/demo"),
            "agents_link": agents_links.pointer("/demo"),
            "store_files": store_files,
            "symlink_copied": store_demo.join("link").exists(),
            "staging_left": [token_dir.exists(), claimed_dir.exists()],
        }),
    );
    j.guard(
        "the install report lists each step",
        report_steps
            == [
                json!({ "kind": "verify", "target": null, "status": "done" }),
                json!({ "kind": "store", "target": null, "status": "done" }),
                json!({ "kind": "link", "target": "claude", "status": "done" }),
                json!({ "kind": "link", "target": "agents", "status": "done" }),
                json!({ "kind": "lock", "target": null, "status": "done" }),
            ],
        json!({ "steps": report_steps }),
    );
    j.guard(
        "a token installs once",
        reused.as_ref().err().map(|e| e.code.as_str()) == Some("skill_preview_expired"),
        json!({ "code": reused.err().map(|e| e.code) }),
    );
    j.guard(
        "the list shows the install with its origin",
        global_row.as_ref().is_some_and(|r| {
            strings(r, "/targets") == ["claude", "agents"]
                && r.pointer("/installed") == Some(&Value::Bool(true))
                && r.pointer("/origin")
                    == Some(&json!({
                        "source": "github",
                        "repo": "code/skill-src",
                        "path": "skills/demo",
                        "ref": "main",
                        "commit": head,
                    }))
        }),
        json!({
            "targets": global_row.as_ref().map(|r| strings(r, "/targets")),
            "installed": global_row.as_ref().and_then(|r| r.pointer("/installed")),
            "origin": global_row.as_ref().and_then(|r| r.pointer("/origin")),
        }),
    );

    j.step("install project for Claude only");
    let commits_before = sandbox.git(&repo, &["rev-list", "--count", "HEAD"]);
    let again = preview(&mut j, &client, &project, "tree/main/skills/demo")
        .await
        .expect("preview demo again");
    j.alias(text(&again, "/token"), "$TOKEN_DEMO_PROJECT");
    install_with(
        &client,
        &project,
        &text(&again, "/token"),
        SkillScope::Project,
        &[SkillTarget::Claude],
    )
    .await
    .expect("install demo into the project");
    let project_store = repo.join(".agents/hyprlayer/skills/demo");
    let project_links = sandbox.listing(&repo.join(".claude/skills"));
    let untracked: Vec<String> = sandbox
        .git(&repo, &["status", "--porcelain", "--untracked-files=all"])
        .lines()
        .filter(|l| l.contains("demo") || l.contains("skills.lock"))
        .map(str::to_string)
        .collect();
    let commits_after = sandbox.git(&repo, &["rev-list", "--count", "HEAD"]);
    let listed = j
        .call(
            &client,
            Request::ListSkillFiles {
                project_path: Some(project.clone()),
            },
        )
        .await
        .expect("list project skills");
    let mut sources: Vec<String> = rows_named(&listed, "demo")
        .iter()
        .map(|r| text(r, "/source"))
        .collect();
    sources.sort();
    j.guard(
        "a project install lands in the checkout, uncommitted",
        project_store.join("SKILL.md").is_file()
            && project_links.pointer("/demo") == Some(&json!("../../.agents/hyprlayer/skills/demo"))
            && std::fs::symlink_metadata(repo.join(".agents/skills/demo")).is_err()
            && untracked.len() == 5
            && untracked.iter().all(|l| l.starts_with("?? "))
            && commits_before == commits_after
            && sources == ["project", "user"],
        json!({
            "store_has_skill": project_store.join("SKILL.md").is_file(),
            "claude_link": project_links.pointer("/demo"),
            "agents_link_absent": std::fs::symlink_metadata(repo.join(".agents/skills/demo")).is_err(),
            "untracked": untracked,
            "commits_unchanged": commits_before == commits_after,
            "row_sources": sources,
        }),
    );

    j.step("concurrent installs serialize");
    let first = preview(&mut j, &client, &project, "tree/main/skills/other")
        .await
        .expect("preview other");
    let second = preview(&mut j, &client, &project, "tree/main/skills/other")
        .await
        .expect("preview other");
    j.alias(text(&first, "/token"), "$TOKEN_OTHER_A");
    j.alias(text(&second, "/token"), "$TOKEN_OTHER_B");
    let (a, b) = tokio::join!(
        client.call(install_request(
            &project,
            &text(&first, "/token"),
            SkillScope::Global,
            &BOTH
        )),
        client.call(install_request(
            &project,
            &text(&second, "/token"),
            SkillScope::Global,
            &BOTH
        )),
    );
    let outcomes = [a.map(|_| ()), b.map(|_| ())];
    let succeeded = outcomes.iter().filter(|r| r.is_ok()).count();
    let taken = outcomes
        .iter()
        .filter(|r| {
            r.as_ref()
                .err()
                .is_some_and(|e| e.code == "skill_name_taken")
        })
        .count();
    let leftovers: Vec<String> = std::fs::read_dir(&skill_store)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with(".tmp-"))
                .collect()
        })
        .unwrap_or_default();
    let lock_keys = lock_skills(&sandbox, &global_lock);
    j.guard(
        "two installs of one name leave one winner and no debris",
        succeeded == 1 && taken == 1 && leftovers.is_empty() && skill_store.join("other/SKILL.md").is_file() && lock_keys == ["demo", "other"],
        json!({ "succeeded": succeeded, "skill_name_taken": taken, "tmp_dirs": leftovers, "lock_keys": lock_keys }),
    );
    j.call(
        &client,
        Request::RemoveSkill {
            project_path: None,
            scope: SkillScope::Global,
            name: "other".into(),
        },
    )
    .await
    .expect("remove other");

    j.step("collisions are refused");
    let commit_skill = preview(&mut j, &client, &project, "tree/main/skills/commit")
        .await
        .expect("preview commit");
    j.alias(text(&commit_skill, "/token"), "$TOKEN_COMMIT");
    let reserved_install = install_with(
        &client,
        &project,
        &text(&commit_skill, "/token"),
        SkillScope::Global,
        &BOTH,
    )
    .await;
    j.guard(
        "a stage command name is reserved in both scopes",
        commit_skill.pointer("/conflicts")
            == Some(&json!([
                { "scope": "project", "reason": "reserved" },
                { "scope": "global", "reason": "reserved" },
            ]))
            && reserved_install.as_ref().err().map(|e| e.code.as_str())
                == Some("skill_name_reserved"),
        json!({
            "conflicts": commit_skill.pointer("/conflicts"),
            "install_code": reserved_install.err().map(|e| e.code),
        }),
    );
    let dup = preview(&mut j, &client, &project, "tree/main/skills/demo")
        .await
        .expect("re-preview demo");
    j.alias(text(&dup, "/token"), "$TOKEN_DEMO_DUP");
    let dup_install = install_with(
        &client,
        &project,
        &text(&dup, "/token"),
        SkillScope::Global,
        &BOTH,
    )
    .await;
    let dup_err = dup_install.as_ref().err();
    j.guard(
        "an installed name conflicts in the scopes that hold it",
        dup.pointer("/conflicts")
            == Some(&json!([
                { "scope": "project", "reason": "installed" },
                { "scope": "global", "reason": "installed" },
            ]))
            && dup_err.is_some_and(|e| {
                e.code == "skill_name_taken" && e.remedy.as_deref() == Some("Remove it first.")
            }),
        json!({
            "conflicts": dup.pointer("/conflicts"),
            "code": dup_err.map(|e| e.code.clone()),
            "remedy": dup_err.map(|e| e.remedy.clone()),
        }),
    );

    // A managed row laid out as the CLI does: a link into `<config>/agents`.
    let bundle_skill = skill_store
        .with_file_name("agents")
        .join("0.0.0/claude/skills/bundlelike");
    write_skill(&bundle_skill, "bundlelike");
    symlink(&bundle_skill, claude_config.join("skills/bundlelike")).expect("link a bundle skill");
    write_skill(&repo.join(".claude/skills/handmade"), "handmade");
    commit_on_branch(&sandbox, &src, "clash", &["bundlelike", "handmade"]);
    let listed = j
        .call(
            &client,
            Request::ListSkillFiles {
                project_path: Some(project.clone()),
            },
        )
        .await
        .expect("list with a bundle skill");
    let bundle_row = rows_named(&listed, "bundlelike").first().copied().cloned();
    let bundle = preview(&mut j, &client, &project, "tree/clash/skills/bundlelike")
        .await
        .expect("preview the bundle clash");
    j.alias(text(&bundle, "/token"), "$TOKEN_BUNDLE");
    let bundle_install = install_with(
        &client,
        &project,
        &text(&bundle, "/token"),
        SkillScope::Global,
        &BOTH,
    )
    .await;
    let bundle_err = bundle_install.as_ref().err();
    j.guard(
        "a bundle skill's name is taken and not removable here",
        bundle_row.as_ref().and_then(|r| r.pointer("/managed")) == Some(&Value::Bool(true))
            && bundle_err.is_some_and(|e| e.code == "skill_name_taken" && e.remedy.is_none()),
        json!({
            "managed": bundle_row.as_ref().and_then(|r| r.pointer("/managed")),
            "code": bundle_err.map(|e| e.code.clone()),
            "remedy": bundle_err.map(|e| e.remedy.clone()),
        }),
    );
    let handmade = preview(&mut j, &client, &project, "tree/clash/skills/handmade")
        .await
        .expect("preview the handmade clash");
    j.alias(text(&handmade, "/token"), "$TOKEN_HANDMADE");
    let handmade_install = install_with(
        &client,
        &project,
        &text(&handmade, "/token"),
        SkillScope::Project,
        &[SkillTarget::Claude],
    )
    .await;
    let handmade_err = handmade_install.as_ref().err();
    j.guard(
        "a hand-made folder is never overwritten",
        handmade.pointer("/conflicts") == Some(&json!([{ "scope": "project", "reason": "taken" }]))
            && handmade_err.is_some_and(|e| e.code == "skill_name_taken" && e.remedy.is_none())
            && repo.join(".claude/skills/handmade/SKILL.md").is_file(),
        json!({
            "conflicts": handmade.pointer("/conflicts"),
            "code": handmade_err.map(|e| e.code.clone()),
            "remedy": handmade_err.map(|e| e.remedy.clone()),
        }),
    );

    j.step("the staged content is what was approved");
    let other = preview(&mut j, &client, &project, "tree/main/skills/other")
        .await
        .expect("preview other again");
    j.alias(text(&other, "/token"), "$TOKEN_TAMPER");
    let staged = staging.join(text(&other, "/token")).join("skill/SKILL.md");
    let mut body = std::fs::read_to_string(&staged).expect("read the staged SKILL.md");
    body.push_str("tampered\n");
    std::fs::write(&staged, body).expect("tamper with the staged SKILL.md");
    let tampered = install_with(
        &client,
        &project,
        &text(&other, "/token"),
        SkillScope::Global,
        &BOTH,
    )
    .await;
    let unknown = install_with(&client, &project, "nope", SkillScope::Global, &BOTH).await;
    let traversal = install_with(&client, &project, "../x", SkillScope::Global, &BOTH).await;
    j.guard(
        "edited staging is refused and installs nothing",
        tampered.as_ref().err().map(|e| e.code.as_str()) == Some("skill_content_changed")
            && !skill_store.join("other").exists()
            && std::fs::symlink_metadata(claude_config.join("skills/other")).is_err()
            && !repo.join(".agents/hyprlayer/skills/other").exists(),
        json!({
            "tampered": tampered.err().map(|e| e.code),
            "installed_anywhere": skill_store.join("other").exists(),
        }),
    );
    j.guard(
        "an unknown or path-like token has expired",
        unknown.as_ref().err().map(|e| e.code.as_str()) == Some("skill_preview_expired")
            && traversal.as_ref().err().map(|e| e.code.as_str()) == Some("skill_preview_expired"),
        json!({ "unknown": unknown.err().map(|e| e.code), "traversal": traversal.err().map(|e| e.code) }),
    );
    let untargeted = preview(&mut j, &client, &project, "tree/main/skills/other")
        .await
        .expect("preview other again");
    j.alias(text(&untargeted, "/token"), "$TOKEN_OTHER_UNTARGETED");
    let refused = install_with(
        &client,
        &project,
        &text(&untargeted, "/token"),
        SkillScope::Global,
        &[],
    )
    .await;
    j.guard(
        "an install with no targets is refused and installs nothing",
        refused.as_ref().err().map(|e| e.code.as_str()) == Some("skill_targets_empty")
            && !skill_store.join("other").exists(),
        json!({ "code": refused.err().map(|e| e.code) }),
    );

    j.step("lockfiles");
    let project_lock =
        std::fs::read_to_string(repo.join(".agents/hyprlayer/skills.lock")).unwrap_or_default();
    let global_lock_value = sandbox.read_json(&global_lock);
    let global_entry = global_lock_value.pointer("/skills/demo");
    let entry_keys: Vec<String> = global_entry
        .and_then(Value::as_object)
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    j.guard(
        "the project lock is sorted, has no installedAt, and ends at version",
        project_lock.contains("\"targets\": [\n        \"claude\"\n      ]")
            && !project_lock.contains("installedAt")
            && project_lock.ends_with("\"version\": 1\n}\n"),
        json!({ "lock": project_lock.lines().collect::<Vec<_>>() }),
    );
    j.guard(
        "the global lock adds installedAt and sorts targets by wire string",
        entry_keys
            == [
                "commit",
                "hash",
                "installedAt",
                "path",
                "ref",
                "repo",
                "source",
                "targets",
            ]
            && global_entry.is_some_and(|e| strings(e, "/targets") == ["agents", "claude"]),
        json!({ "lock": global_lock_value }),
    );

    j.step("a copied install still counts");
    let link = repo.join(".claude/skills/demo");
    remove_symlink(&link).expect("remove the project link");
    copy_tree(&project_store, &link);
    // The mode bit is outside the hash, so losing it (a Windows checkout) keeps the copy ours.
    #[cfg(unix)] // windows: the copy has no executable bit to lose
    std::fs::set_permissions(
        link.join("scripts/run.sh"),
        std::os::unix::fs::PermissionsExt::from_mode(0o644),
    )
    .expect("drop the executable bit");
    let project_demo = |rows: &Value| {
        rows_named(rows, "demo")
            .into_iter()
            .find(|r| text(r, "/source") == "project")
            .cloned()
    };
    let listed = j
        .call(
            &client,
            Request::ListSkillFiles {
                project_path: Some(project.clone()),
            },
        )
        .await
        .expect("list with a copy");
    let copied = project_demo(&listed);
    std::fs::write(
        link.join("SKILL.md"),
        format!(
            "{}edited\n",
            std::fs::read_to_string(link.join("SKILL.md")).unwrap_or_default()
        ),
    )
    .expect("edit the copy");
    let listed = j
        .call(
            &client,
            Request::ListSkillFiles {
                project_path: Some(project.clone()),
            },
        )
        .await
        .expect("list with an edited copy");
    let edited = project_demo(&listed);
    std::fs::remove_dir_all(&link).expect("remove the copy");
    symlink("../../.agents/hyprlayer/skills/demo", &link).expect("restore the link");
    j.guard(
        "a pristine copy is installed; an edited copy is not",
        copied.as_ref().is_some_and(|r| r.pointer("/installed") == Some(&Value::Bool(true)) && r.pointer("/origin").is_some_and(|o| !o.is_null()))
            && edited.as_ref().is_some_and(|r| r.pointer("/installed") == Some(&Value::Bool(false)) && r.pointer("/origin").is_none_or(Value::is_null)),
        json!({
            "pristine_installed": copied.as_ref().and_then(|r| r.pointer("/installed")),
            "pristine_has_origin": copied.as_ref().is_some_and(|r| r.pointer("/origin").is_some_and(|o| !o.is_null())),
            "edited_installed": edited.as_ref().and_then(|r| r.pointer("/installed")),
            "edited_has_origin": edited.as_ref().is_some_and(|r| r.pointer("/origin").is_some_and(|o| !o.is_null())),
        }),
    );

    let links = [
        claude_config.join("skills/demo"),
        sandbox.home.join(".agents/skills/demo"),
    ];
    for link in &links {
        remove_symlink(link).expect("remove a global link");
        copy_tree(&store_demo, link);
        hyprlayer_core::skill_sources::layout::mark_copy(link).expect("mark the copy");
    }
    let listed = j
        .call(&client, Request::ListSkillFiles { project_path: None })
        .await
        .expect("list with two copies");
    for link in &links {
        std::fs::remove_dir_all(link).expect("remove a global copy");
        symlink(&store_demo, link).expect("restore the global link");
    }
    let rows: Vec<Value> = rows_named(&listed, "demo")
        .into_iter()
        .map(|row| json!({ "targets": strings(row, "/targets"), "installed": row["installed"] }))
        .collect();
    j.guard(
        "a skill copied for both targets is listed once",
        rows == [json!({ "targets": ["claude", "agents"], "installed": true })],
        json!(rows),
    );

    j.step("an install that can't write names the path");
    let locked = sandbox.fixture_repo("locked", &[("README.md", "# locked\n")]);
    let skills_dir = locked.join(".claude/skills");
    #[cfg(unix)]
    {
        std::fs::create_dir_all(&skills_dir).expect("create the skills dir");
        std::fs::set_permissions(
            &skills_dir,
            std::os::unix::fs::PermissionsExt::from_mode(0o555),
        )
        .expect("make the skills dir read-only");
    }
    // WHY: a read-only dir on Windows still takes new entries.
    #[cfg(windows)]
    {
        std::fs::create_dir_all(locked.join(".claude")).expect("create .claude");
        std::fs::write(&skills_dir, "").expect("a file where the skills dir goes");
    }
    let locked_path = locked.display().to_string();
    let staged = preview(&mut j, &client, &locked_path, "tree/main/skills/demo")
        .await
        .expect("preview for the locked project");
    j.alias(text(&staged, "/token"), "$TOKEN_DEMO_LOCKED");
    let refused = install_with(
        &client,
        &locked_path,
        &text(&staged, "/token"),
        SkillScope::Project,
        &[SkillTarget::Claude],
    )
    .await
    .err()
    .map(|e| e.message)
    .unwrap_or_default();
    let named = refused.contains(&skills_dir.display().to_string());
    j.guard(
        "the error names where the install couldn't write",
        named,
        match named {
            true => json!(true),
            false => json!(refused),
        },
    );

    Box::pin(check_skills_sh_step(
        &mut j,
        &client,
        &sandbox,
        &project,
        &demo_hash,
        &global_lock,
        &skill_store,
        &api_requests,
        &official_mode,
    ))
    .await;

    j.step("updates");
    let other = preview(&mut j, &client, &project, "tree/v1/skills/other")
        .await
        .expect("preview other at the tag");
    j.alias(text(&other, "/token"), "$TOKEN_OTHER_V1");
    install_with(
        &client,
        &project,
        &text(&other, "/token"),
        SkillScope::Global,
        &BOTH,
    )
    .await
    .expect("install other from the tag");
    let demo_md = src.join("skills/demo/SKILL.md");
    std::fs::write(
        &demo_md,
        format!(
            "{}Updated line.\n",
            std::fs::read_to_string(&demo_md).unwrap_or_default()
        ),
    )
    .expect("change demo upstream");
    sandbox.git(&src, &["add", "--all"]);
    sandbox.git(&src, &["commit", "--quiet", "--message", "Update demo"]);
    let new_head = sandbox.git(&src, &["rev-parse", "HEAD"]);
    j.alias(new_head.clone(), "$HEAD_UPDATE");
    let checked = j
        .call(
            &client,
            Request::CheckSkillUpdates {
                project_path: Some(project.clone()),
            },
        )
        .await
        .expect("check for updates");
    let checked_rows: Vec<Value> = checked
        .as_array()
        .map(|all| {
            all.iter()
                .map(|u| {
                    json!({
                        "name": u.pointer("/name"),
                        "scope": u.pointer("/scope"),
                        "ref": u.pointer("/ref"),
                        "current_is_head": text(u, "/current") == head,
                        "latest_is_new_head": text(u, "/latest") == new_head,
                        "latest_is_current": text(u, "/latest") == text(u, "/current"),
                        "updateAvailable": u.pointer("/updateAvailable"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    j.guard(
        "a branch install floats; a tag install is pinned",
        checked_rows
            == [
                json!({ "name": "demo", "scope": "project", "ref": "main", "current_is_head": true, "latest_is_new_head": true, "latest_is_current": false, "updateAvailable": true }),
                json!({ "name": "demo", "scope": "global", "ref": "main", "current_is_head": true, "latest_is_new_head": true, "latest_is_current": false, "updateAvailable": true }),
                json!({ "name": "other", "scope": "global", "ref": "v1", "current_is_head": true, "latest_is_new_head": false, "latest_is_current": true, "updateAvailable": false }),
            ],
        json!({ "updates": checked_rows }),
    );

    let old_hash = lock_field(&sandbox, &global_lock, "demo", "hash");
    let claude_before = sandbox.listing(&claude_config.join("skills"));
    let agents_before = sandbox.listing(&sandbox.home.join(".agents/skills"));
    let update = j
        .call(
            &client,
            Request::PreviewSkillUpdate {
                project_path: Some(project.clone()),
                scope: SkillScope::Global,
                name: "demo".into(),
            },
        )
        .await
        .expect("preview the demo update");
    j.alias(text(&update, "/token"), "$TOKEN_UPDATE_GLOBAL");
    j.guard(
        "an update preview keeps the folder and summarizes the change",
        text(&update, "/name") == "demo"
            && text(&update, "/hash") != old_hash
            && text(&update, "/commit") == new_head
            && update.pointer("/changes")
                == Some(&json!({ "added": [], "removed": [], "changed": ["SKILL.md"] })),
        json!({
            "name": text(&update, "/name"),
            "hash_differs": text(&update, "/hash") != old_hash,
            "commit_is_new_head": text(&update, "/commit") == new_head,
            "changes": update.pointer("/changes"),
        }),
    );
    // The targets argument is ignored for a replace: the lock's are authoritative.
    let applied = j
        .call(
            &client,
            install_request(&project, &text(&update, "/token"), SkillScope::Global, &[]),
        )
        .await
        .expect("apply the update");
    let applied_steps: Vec<Value> = applied
        .pointer("/steps")
        .and_then(Value::as_array)
        .map(|all| {
            all.iter()
                .map(|s| json!({ "kind": s.pointer("/kind"), "target": s.pointer("/target"), "detail": s.pointer("/detail") }))
                .collect()
        })
        .unwrap_or_default();
    let debris = |dirs: &[&Path]| -> Vec<String> {
        dirs.iter()
            .filter_map(|dir| std::fs::read_dir(dir).ok())
            .flat_map(|entries| entries.flatten())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".old-") || n.starts_with(".tmp-") || n.starts_with(".demo."))
            .collect()
    };
    let claude_skills = claude_config.join("skills");
    let agents_skills = sandbox.home.join(".agents/skills");
    let global_debris = debris(&[&skill_store, &claude_skills, &agents_skills]);
    j.guard(
        "applying an update swaps the store in place",
        lock_field(&sandbox, &global_lock, "demo", "commit") == new_head
            && lock_field(&sandbox, &global_lock, "demo", "hash") == text(&update, "/hash")
            && std::fs::read_to_string(skill_store.join("demo/SKILL.md"))
                .unwrap_or_default()
                .contains("Updated line.")
            && sandbox.listing(&claude_skills) == claude_before
            && sandbox.listing(&agents_skills) == agents_before
            && global_debris.is_empty(),
        json!({
            "steps": applied_steps,
            "lock_commit_is_new_head": lock_field(&sandbox, &global_lock, "demo", "commit") == new_head,
            "lock_hash_is_previewed": lock_field(&sandbox, &global_lock, "demo", "hash") == text(&update, "/hash"),
            "store_has_new_line": std::fs::read_to_string(skill_store.join("demo/SKILL.md")).unwrap_or_default().contains("Updated line."),
            "links_unchanged": [sandbox.listing(&claude_skills) == claude_before, sandbox.listing(&agents_skills) == agents_before],
            "debris": global_debris,
        }),
    );

    let project_link = repo.join(".claude/skills/demo");
    remove_symlink(&project_link).expect("unlink the project demo");
    copy_tree(&project_store, &project_link);
    let project_update = j
        .call(
            &client,
            Request::PreviewSkillUpdate {
                project_path: Some(project.clone()),
                scope: SkillScope::Project,
                name: "demo".into(),
            },
        )
        .await
        .expect("preview the project update");
    j.alias(text(&project_update, "/token"), "$TOKEN_UPDATE_PROJECT");
    install_with(
        &client,
        &project,
        &text(&project_update, "/token"),
        SkillScope::Project,
        &[SkillTarget::Claude],
    )
    .await
    .expect("apply the project update");
    let listed = j
        .call(
            &client,
            Request::ListSkillFiles {
                project_path: Some(project.clone()),
            },
        )
        .await
        .expect("list after the copy refresh");
    let refreshed = project_demo(&listed);
    let copy_is_dir = std::fs::symlink_metadata(&project_link).is_ok_and(|m| m.is_dir());
    let project_debris = debris(&[
        &repo.join(".agents/hyprlayer/skills"),
        &repo.join(".claude/skills"),
    ]);
    j.guard(
        "a copy-fallback install is refreshed and stays installed",
        copy_is_dir
            && std::fs::read_to_string(project_link.join("SKILL.md"))
                .unwrap_or_default()
                .contains("Updated line.")
            && refreshed.as_ref().is_some_and(|r| r.pointer("/installed") == Some(&Value::Bool(true)))
            && project_debris.is_empty(),
        json!({
            "copy_is_dir": copy_is_dir,
            "copy_has_new_line": std::fs::read_to_string(project_link.join("SKILL.md")).unwrap_or_default().contains("Updated line."),
            "installed": refreshed.as_ref().and_then(|r| r.pointer("/installed")),
            "debris": project_debris,
        }),
    );
    std::fs::remove_dir_all(&project_link).expect("remove the refreshed copy");
    symlink("../../.agents/hyprlayer/skills/demo", &project_link)
        .expect("restore the project link");
    j.call(
        &client,
        Request::RemoveSkill {
            project_path: None,
            scope: SkillScope::Global,
            name: "other".into(),
        },
    )
    .await
    .expect("remove other");

    j.step("restore repairs from the lock");
    let good_hash = lock_field(&sandbox, &global_lock, "demo", "hash");
    let agents_demo = sandbox.home.join(".agents/skills/demo");
    remove_symlink(&agents_demo).expect("drop the agents link");
    std::fs::remove_dir_all(skill_store.join("demo")).expect("drop the global store");
    let states = j
        .call(
            &client,
            Request::ListSkillLocks {
                project_path: Some(project.clone()),
            },
        )
        .await
        .expect("list lock states");
    j.guard(
        "a missing store shows as missing",
        states
            == json!([
                { "name": "demo", "scope": "project", "state": "ok" },
                { "name": "demo", "scope": "global", "state": "missing" },
            ]),
        json!({ "states": states }),
    );
    let refetched = j
        .call(
            &client,
            Request::RestoreSkills {
                project_path: Some(project.clone()),
                scope: SkillScope::Global,
            },
        )
        .await
        .expect("restore the global scope");
    let store_hash = hyprlayer_core::skill_sources::content_hash(&skill_store.join("demo")).ok();
    j.guard(
        "restore refetches the locked commit and relinks",
        refetched
            == json!({
                "scope": "global",
                "entries": [{ "name": "demo", "outcome": "refetched", "preview": null, "detail": null }],
            })
            && store_hash.as_deref() == Some(good_hash.as_str())
            && sandbox.listing(&agents_skills).pointer("/demo") == Some(&json!(skill_store.join("demo"))),
        json!({
            "report": refetched,
            "store_hash_matches_lock": store_hash.as_deref() == Some(good_hash.as_str()),
            "agents_link": sandbox.listing(&agents_skills).pointer("/demo"),
        }),
    );

    // A committed symlink checked out on Windows is a text file.
    remove_symlink(&project_link).expect("drop the project link");
    std::fs::write(&project_link, "../../.agents/hyprlayer/skills/demo\n")
        .expect("write a text link");
    let states = j
        .call(
            &client,
            Request::ListSkillLocks {
                project_path: Some(project.clone()),
            },
        )
        .await
        .expect("list lock states with a text link");
    let relinked = j
        .call(
            &client,
            Request::RestoreSkills {
                project_path: Some(project.clone()),
                scope: SkillScope::Project,
            },
        )
        .await
        .expect("restore the project scope");
    let repaired =
        std::fs::symlink_metadata(&project_link).is_ok_and(|m| m.file_type().is_symlink());
    j.guard(
        "a text-file link is broken, then relinked as a symlink",
        states.pointer("/0/state") == Some(&json!("broken"))
            && relinked.pointer("/entries/0/outcome") == Some(&json!("relinked"))
            && repaired,
        json!({
            "state": states.pointer("/0/state"),
            "outcome": relinked.pointer("/entries/0/outcome"),
            "is_symlink": repaired,
        }),
    );

    let mut tampered = sandbox.read_json(&global_lock);
    if let Some(slot) = tampered.pointer_mut("/skills/demo/hash") {
        *slot = json!("sha256:0000000000000000000000000000000000000000000000000000000000000000");
    }
    std::fs::write(
        &global_lock,
        serde_json::to_string_pretty(&tampered).unwrap_or_default() + "\n",
    )
    .expect("edit the lock hash");
    std::fs::remove_dir_all(skill_store.join("demo")).expect("drop the store again");
    let approval = j
        .call(
            &client,
            Request::RestoreSkills {
                project_path: Some(project.clone()),
                scope: SkillScope::Global,
            },
        )
        .await
        .expect("restore against a changed lock");
    let pending = approval
        .pointer("/entries/0/preview")
        .cloned()
        .unwrap_or(Value::Null);
    j.alias(text(&pending, "/token"), "$TOKEN_RESTORE");
    j.guard(
        "content that differs from the lock needs approval",
        approval.pointer("/entries/0/outcome") == Some(&json!("needsApproval"))
            && text(&pending, "/hash") == good_hash
            && pending.pointer("/changes").is_some_and(Value::is_null),
        json!({
            "outcome": approval.pointer("/entries/0/outcome"),
            "preview_hash_is_real": text(&pending, "/hash") == good_hash,
            "changes": pending.pointer("/changes"),
        }),
    );
    let approved = install_with(
        &client,
        &project,
        &text(&pending, "/token"),
        SkillScope::Global,
        &BOTH,
    )
    .await;
    j.guard(
        "approving a restore refills the store and fixes the lock",
        approved.is_ok()
            && skill_store.join("demo/SKILL.md").is_file()
            && claude_skills.join("demo/SKILL.md").is_file()
            && agents_skills.join("demo/SKILL.md").is_file()
            && lock_field(&sandbox, &global_lock, "demo", "hash") == good_hash,
        json!({
            "install_ok": approved.is_ok(),
            "store_back": skill_store.join("demo/SKILL.md").is_file(),
            "links_resolve": [claude_skills.join("demo/SKILL.md").is_file(), agents_skills.join("demo/SKILL.md").is_file()],
            "lock_hash_fixed": lock_field(&sandbox, &global_lock, "demo", "hash") == good_hash,
        }),
    );

    j.step("skillfish.json lists candidates");
    let project_fish = repo.join("skillfish.json");
    let home_fish = sandbox.home.join("skillfish.json");
    let project_fish_text = r#"{"version":1,"skills":["code/skill-src@main/skills/demo","code/skill-src/skills/other","nonsense"]}"#;
    let home_fish_text = r#"{"version":1,"skills":["code/skill-src/skills/other"]}"#;
    std::fs::write(&project_fish, project_fish_text).expect("write the project skillfish.json");
    std::fs::write(&home_fish, home_fish_text).expect("write the home skillfish.json");
    let candidates = j
        .call(
            &client,
            Request::ListSkillfishCandidates {
                project_path: Some(project.clone()),
            },
        )
        .await
        .expect("list skillfish candidates");
    let imported = j
        .call(
            &client,
            preview_request(&project, "code/skill-src/skills/other"),
        )
        .await
        .expect("preview a candidate spec");
    j.alias(text(&imported, "/token"), "$TOKEN_SKILLFISH");
    let untouched = std::fs::read_to_string(&project_fish).ok().as_deref()
        == Some(project_fish_text)
        && std::fs::read_to_string(&home_fish).ok().as_deref() == Some(home_fish_text);
    j.guard(
        "candidates list uninstalled specs, skip nonsense, and never rewrite the file",
        candidates
            == json!([
                { "scope": "project", "spec": "code/skill-src@main/skills/demo", "installed": true },
                { "scope": "project", "spec": "code/skill-src/skills/other", "installed": false },
                { "scope": "global", "spec": "code/skill-src/skills/other", "installed": false },
            ])
            && text(&imported, "/name") == "other"
            && untouched,
        json!({
            "candidates": candidates,
            "preview_name": text(&imported, "/name"),
            "files_untouched": untouched,
        }),
    );
    std::fs::remove_file(&project_fish).expect("delete the project skillfish.json");
    std::fs::remove_file(&home_fish).expect("delete the home skillfish.json");

    j.step("remove");
    j.call(
        &client,
        Request::RemoveSkill {
            project_path: None,
            scope: SkillScope::Global,
            name: "demo".into(),
        },
    )
    .await
    .expect("remove demo globally");
    j.guard(
        "removing a global install deletes its links, store and lock",
        std::fs::symlink_metadata(claude_config.join("skills/demo")).is_err()
            && std::fs::symlink_metadata(sandbox.home.join(".agents/skills/demo")).is_err()
            && !skill_store.exists()
            && !global_lock.exists()
            && std::fs::symlink_metadata(claude_config.join("skills/bundlelike")).is_ok(),
        json!({
            "claude_link_gone": std::fs::symlink_metadata(claude_config.join("skills/demo")).is_err(),
            "agents_link_gone": std::fs::symlink_metadata(sandbox.home.join(".agents/skills/demo")).is_err(),
            "store_gone": !skill_store.exists(),
            "lock_gone": !global_lock.exists(),
            "bundle_link_kept": std::fs::symlink_metadata(claude_config.join("skills/bundlelike")).is_ok(),
        }),
    );
    j.call(
        &client,
        Request::RemoveSkill {
            project_path: Some(project.clone()),
            scope: SkillScope::Project,
            name: "sibling".into(),
        },
    )
    .await
    .expect("remove sibling");
    j.guard(
        "a lockless owned skill is removed, leaving the store root while demo stays",
        std::fs::symlink_metadata(repo.join(".claude/skills/sibling")).is_err()
            && std::fs::symlink_metadata(repo.join(".agents/skills/sibling")).is_err()
            && !repo.join(".agents/hyprlayer/skills/sibling").exists()
            && repo.join(".agents/hyprlayer").is_dir(),
        json!({
            "links_gone": [
                std::fs::symlink_metadata(repo.join(".claude/skills/sibling")).is_err(),
                std::fs::symlink_metadata(repo.join(".agents/skills/sibling")).is_err(),
            ],
            "store_gone": !repo.join(".agents/hyprlayer/skills/sibling").exists(),
            "store_root_kept": repo.join(".agents/hyprlayer").is_dir(),
        }),
    );
    remove_symlink(&link).expect("unlink the project demo");
    copy_tree(&project_store, &link);
    j.call(
        &client,
        Request::RemoveSkill {
            project_path: Some(project.clone()),
            scope: SkillScope::Project,
            name: "demo".into(),
        },
    )
    .await
    .expect("remove demo from the project");
    j.guard(
        "a copy-fallback install is removed with its store, lock and empty root",
        std::fs::symlink_metadata(&link).is_err()
            && !project_store.exists()
            && !repo.join(".agents/hyprlayer").exists(),
        json!({
            "copy_gone": std::fs::symlink_metadata(&link).is_err(),
            "store_gone": !project_store.exists(),
            "store_root_gone": !repo.join(".agents/hyprlayer").exists(),
        }),
    );
    let again = j
        .call(
            &client,
            Request::RemoveSkill {
                project_path: Some(project.clone()),
                scope: SkillScope::Project,
                name: "demo".into(),
            },
        )
        .await;
    let foreign = j
        .call(
            &client,
            Request::RemoveSkill {
                project_path: Some(project.clone()),
                scope: SkillScope::Project,
                name: "handmade".into(),
            },
        )
        .await;
    j.guard(
        "nothing owned means skill_not_installed, and foreign folders survive",
        again.as_ref().err().map(|e| e.code.as_str()) == Some("skill_not_installed")
            && foreign.as_ref().err().map(|e| e.code.as_str()) == Some("skill_not_installed")
            && repo.join(".claude/skills/handmade/SKILL.md").is_file(),
        json!({
            "again": again.err().map(|e| e.code),
            "handmade": foreign.err().map(|e| e.code),
            "handmade_kept": repo.join(".claude/skills/handmade/SKILL.md").is_file(),
        }),
    );

    j.step("a committed skill link checked out without symlinks is loadable in the worktree");
    let committed_md = "---\nname: committed\ndescription: Committed skill.\n---\n\nBody.\n";
    let locked = ["newline", "mine", "gone", "edited"];
    for folder in ["committed"].into_iter().chain(locked) {
        let store = repo.join(".agents/hyprlayer/skills").join(folder);
        std::fs::create_dir_all(&store).expect("create the committed store");
        std::fs::write(store.join("SKILL.md"), committed_md).expect("write it");
    }
    let lock_entries: serde_json::Map<String, Value> = locked
        .iter()
        .map(|folder| {
            let hash = hyprlayer_core::skill_sources::content_hash(
                &repo.join(".agents/hyprlayer/skills").join(folder),
            )
            .expect("hash the committed store");
            let entry = json!({
                "commit": "0000000000000000000000000000000000000000",
                "hash": hash,
                "path": "skills/other",
                "ref": "main",
                "repo": "code/skill-src",
                "source": "github",
                "targets": ["claude"],
            });
            (folder.to_string(), entry)
        })
        .collect();
    std::fs::write(
        repo.join(".agents/hyprlayer/skills.lock"),
        serde_json::to_string_pretty(&json!({ "skills": lock_entries, "version": 1 }))
            .expect("serialize the lock"),
    )
    .expect("write the committed lock");
    sandbox.git(&repo, &["add", ".agents/hyprlayer"]);
    let committed_links = [
        (
            ".claude/skills/committed",
            "../../.agents/hyprlayer/skills/committed",
        ),
        (".agents/skills/committed", "../hyprlayer/skills/committed"),
    ];
    let others = [
        (
            ".claude/skills/newline",
            "../../.agents/hyprlayer/skills/newline\n",
        ),
        (".claude/skills/mine", "../../.agents/hyprlayer/skills/mine"),
        (".claude/skills/gone", "../../.agents/hyprlayer/skills/gone"),
        (
            ".claude/skills/edited",
            "../../.agents/hyprlayer/skills/edited",
        ),
    ];
    let link_text = sandbox.root.join("committed-link-target");
    for (link, target) in committed_links.into_iter().chain(others) {
        std::fs::write(&link_text, target).expect("write the link text");
        let blob = sandbox.git(
            &repo,
            &["hash-object", "-w", &link_text.display().to_string()],
        );
        sandbox.git(
            &repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{},{link}", blob.trim()),
            ],
        );
    }
    sandbox.git(
        &repo,
        &["commit", "--quiet", "--message", "Commit a project skill"],
    );
    sandbox.git(&repo, &["config", "core.symlinks", "false"]);
    let ws = create_workstream(&mut j, &client, &project, "Committed links").await;
    let ws_id = text(&ws, "/item/id");
    let rels: Vec<&str> = committed_links.iter().map(|(link, _)| *link).collect();
    let loadable = |wt: &Path| {
        rels.iter().all(|rel| {
            let link = wt.join(rel);
            std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink())
                && std::fs::read_to_string(link.join("SKILL.md")).is_ok_and(|t| t == committed_md)
        })
    };
    let stubs = |wt: &Path| {
        rels.iter()
            .all(|rel| std::fs::symlink_metadata(wt.join(rel)).is_ok_and(|m| m.is_file()))
    };
    let git_dirty = |wt: &Path| -> Vec<String> {
        sandbox
            .git(wt, &["status", "--porcelain", "--untracked-files=all"])
            .lines()
            .filter(|l| l.contains("skills"))
            .map(str::to_string)
            .collect()
    };
    let index_as_expected = |wt: &Path| {
        let listed = sandbox.git(wt, &["ls-files", "-v", "--", rels[0], rels[1]]);
        listed.lines().count() == 2 && listed.lines().all(|l| l.starts_with("H "))
    };
    let app_dirty = async |id: &str| -> Vec<String> {
        client
            .worktree_git_status(id.to_string())
            .await
            .map(|status| {
                status
                    .staged
                    .iter()
                    .chain(&status.unstaged)
                    .map(|f| f.path.clone())
                    .filter(|p| p.contains("skills"))
                    .collect()
            })
            .unwrap_or_else(|e| vec![format!("error: {}", e.code)])
    };
    let worktree = std::path::PathBuf::from(text(&ws, "/item/worktreePath"));
    let commands = j
        .call(&client, Request::ListSlashCommands { id: ws_id.clone() })
        .await
        .expect("list_slash_commands");
    let (made, cli_dirty, flags, app) = (
        loadable(&worktree),
        git_dirty(&worktree),
        index_as_expected(&worktree),
        app_dirty(&ws_id).await,
    );
    let symlinks_off = sandbox.git(&worktree, &["config", "core.symlinks"]).trim() == "false";
    let listed = !rows_named(&commands, "committed").is_empty();
    j.guard(
        "a new worktree's committed links are links its agents load, and git status stays clean",
        symlinks_off && made && listed && flags && cli_dirty.is_empty() && app.is_empty(),
        json!({
            "symlinksOff": symlinks_off,
            "loadable": made,
            "slashCommand": listed,
            "indexAsExpected": flags,
            "gitStatus": cli_dirty,
            "appStatus": app,
        }),
    );

    sandbox.git(
        &worktree,
        &["update-index", "--no-skip-worktree", "--", rels[0], rels[1]],
    );
    rels.iter()
        .for_each(|rel| remove_symlink(worktree.join(rel)).expect("unlink"));
    sandbox.git(&worktree, &["checkout", "--", rels[0], rels[1]]);
    let stubbed = stubs(&worktree);
    j.call(
        &client,
        Request::RestoreSkills {
            project_path: Some(worktree.display().to_string()),
            scope: SkillScope::Project,
        },
    )
    .await
    .expect("restore the worktree's skills");
    let (made, cli_dirty, app) = (
        loadable(&worktree),
        git_dirty(&worktree),
        app_dirty(&ws_id).await,
    );
    j.guard(
        "a stub checked out again in a live worktree is linked by Restore, and git status stays clean",
        stubbed && made && cli_dirty.is_empty() && app.is_empty(),
        json!({ "stubs": stubbed, "loadable": made, "gitStatus": cli_dirty, "appStatus": app }),
    );

    let (newline, mine, gone, edited) = (
        worktree.join(".claude/skills/newline"),
        worktree.join(".claude/skills/mine"),
        worktree.join(".claude/skills/gone"),
        worktree.join(".claude/skills/edited"),
    );
    remove_symlink(&edited).expect("unlink edited");
    std::fs::write(&edited, "../../.agents/hyprlayer/skills/edited\r\n").expect("edit the stub");
    remove_symlink(&mine).expect("unlink mine");
    sandbox.git(&worktree, &["checkout", "--", ".claude/skills/mine"]);
    sandbox.git(
        &worktree,
        &[
            "update-index",
            "--skip-worktree",
            "--",
            ".claude/skills/mine",
        ],
    );
    remove_symlink(&gone).expect("unlink gone");
    rels.iter()
        .for_each(|rel| remove_symlink(worktree.join(rel)).expect("unlink committed"));
    sandbox.git(&worktree, &["checkout", "--", rels[0], rels[1]]);
    let skills_dir = worktree.join(".claude/skills");
    let notes = [
        (
            ".committed.old-11111111-2222-4333-8444-555555555555",
            "my notes\n",
        ),
        (
            ".notes.old-aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
            "more notes\n",
        ),
        (
            ".newline.old-bbbbbbbb-cccc-4ddd-8eee-ffffffffffff",
            "notes on newline\n",
        ),
        (
            ".edited.tmp-cccccccc-dddd-4eee-8fff-000000000000",
            "notes on edited\n",
        ),
    ];
    notes.iter().for_each(|(name, body)| {
        std::fs::write(skills_dir.join(name), body).expect("write the person's file")
    });
    let lookalike_link = skills_dir.join(".notes.tmp-aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee");
    symlink("../../README.md", &lookalike_link).expect("link the person's own link");
    let hook = sandbox.root.join("fsmonitor-hook");
    let hook_ran = sandbox.root.join("fsmonitor-ran");
    std::fs::write(
        &hook,
        format!("#!/bin/sh\necho ran > '{}'\nexit 1\n", hook_ran.display()),
    )
    .expect("write the fsmonitor hook");
    #[cfg(unix)] // windows: git runs the hook through its shell, so it needs no executable bit
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("make the hook executable");
    let hook_path = hook.display().to_string().replace('\\', "/");
    sandbox.git(&worktree, &["config", "core.fsmonitor", &hook_path]);
    let report = j
        .call(
            &client,
            Request::RestoreSkills {
                project_path: Some(worktree.display().to_string()),
                scope: SkillScope::Project,
            },
        )
        .await
        .expect("restore the worktree's skills again");
    sandbox.git(&worktree, &["config", "--unset", "core.fsmonitor"]);
    let ran_git = hook_ran.exists();
    let index_lock = sandbox
        .git(&worktree, &["rev-parse", "--git-path", "index.lock"])
        .trim()
        .to_string();
    let index_locked = worktree.join(&index_lock).exists() || Path::new(&index_lock).exists();
    let notes_kept = notes.iter().all(|(name, body)| {
        std::fs::read_to_string(skills_dir.join(name)).is_ok_and(|t| t == *body)
    });
    let link_kept =
        std::fs::symlink_metadata(&lookalike_link).is_ok_and(|m| m.file_type().is_symlink());
    let outcomes: BTreeMap<String, String> = report
        .pointer("/entries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|e| (text(e, "/name"), text(e, "/outcome")))
        .collect();
    let details: BTreeMap<String, String> = report
        .pointer("/entries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|e| {
            (
                text(e, "/name"),
                e.pointer("/detail")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            )
        })
        .collect();
    let hinted = |f: &str, hint: &str| details.get(f).is_some_and(|d| d.contains(hint));
    let explained = hinted("gone", "`git checkout -- .claude/skills/gone`")
        && hinted("edited", "`git checkout -- .claude/skills/edited`")
        && hinted(
            "mine",
            "`git update-index --no-skip-worktree -- .claude/skills/mine`",
        )
        && hinted("newline", "Committing that link again")
        && !hinted("newline", "git checkout");
    let is_file = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
    let mine_flag = sandbox.git(&worktree, &["ls-files", "-v", "--", ".claude/skills/mine"]);
    let mut others_dirty: Vec<String> = git_dirty(&worktree)
        .iter()
        .map(|l| l.trim().to_string())
        .collect();
    others_dirty.sort();
    j.guard(
        "Restore leaves a locked skill's stray-byte blob, skip-worktree entry, deleted link, edited stub and the person's lookalike files alone, says why, and runs no git",
        is_file(&newline)
            && is_file(&mine)
            && is_file(&edited)
            && mine_flag.starts_with("S ")
            && std::fs::symlink_metadata(&gone).is_err()
            && loadable(&worktree)
            && notes_kept
            && link_kept
            && !ran_git
            && !index_locked
            && others_dirty
                == [
                    "?? .claude/skills/.committed.old-11111111-2222-4333-8444-555555555555",
                    "?? .claude/skills/.edited.tmp-cccccccc-dddd-4eee-8fff-000000000000",
                    "?? .claude/skills/.newline.old-bbbbbbbb-cccc-4ddd-8eee-ffffffffffff",
                    "?? .claude/skills/.notes.old-aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
                    "?? .claude/skills/.notes.tmp-aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
                    "D .claude/skills/gone",
                    "M .claude/skills/edited",
                ]
            && locked.iter().all(|f| outcomes.get(*f).map(String::as_str) == Some("skipped"))
            && explained,
        json!({
            "newlineStub": is_file(&newline),
            "mineStub": is_file(&mine),
            "editedStub": is_file(&edited),
            "mineFlag": mine_flag.chars().next(),
            "goneAbsent": std::fs::symlink_metadata(&gone).is_err(),
            "committedLoadable": loadable(&worktree),
            "lookalikesKept": notes_kept && link_kept,
            "ranGit": ran_git,
            "indexLocked": index_locked,
            "gitStatus": others_dirty,
            "outcomes": outcomes,
            "explained": explained,
        }),
    );
    notes.iter().for_each(|(name, _)| {
        let _ = std::fs::remove_file(skills_dir.join(name));
    });
    remove_symlink(&lookalike_link).expect("remove the person's link");
    sandbox.git(&worktree, &["checkout", "--", ".claude/skills/edited"]);
    sandbox.git(
        &worktree,
        &[
            "update-index",
            "--no-skip-worktree",
            "--",
            ".claude/skills/mine",
        ],
    );
    sandbox.git(&worktree, &["checkout", "--", ".claude/skills/mine"]);
    sandbox.git(&worktree, &["checkout", "--", ".claude/skills/gone"]);
    j.call(
        &client,
        Request::RestoreSkills {
            project_path: Some(worktree.display().to_string()),
            scope: SkillScope::Project,
        },
    )
    .await
    .expect("restore after the hinted commands");
    let linked = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    let hinted_back = [&mine, &gone, &edited].map(|p| linked(p));
    j.guard(
        "the hinted git commands put back links the next Restore makes loadable, and a link committed with other bytes stays",
        hinted_back.iter().all(|l| *l) && is_file(&newline),
        json!({ "mineGoneEdited": hinted_back, "newlineStub": is_file(&newline) }),
    );

    j.step("a swap whose put-back fails keeps its record until it succeeds");
    let gitdir = std::path::PathBuf::from(
        sandbox
            .git(&worktree, &["rev-parse", "--absolute-git-dir"])
            .trim(),
    );
    let journal = gitdir.join("hyprlayer-links");
    let seed = |rel: &str, target: &str, id: &str, side: &str| {
        let link = worktree.join(rel);
        let name = link
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let (old, tmp) = (
            link.with_file_name(format!(".{name}.old-{id}")),
            link.with_file_name(format!(".{name}.tmp-{id}")),
        );
        remove_symlink(&link).expect("unlink before the seeded swap");
        std::fs::write(&old, target).expect("set the stub aside");
        symlink(target, &tmp).expect("make the temp link");
        std::fs::create_dir_all(&journal).expect("create the journal");
        std::fs::write(journal.join(id), format!("{side} committed")).expect("record the swap");
        (link, old, tmp, journal.join(id))
    };
    let (held_link, held_old, held_tmp, held_record) = seed(
        rels[1],
        committed_links[1].1,
        "22222222-3333-4444-8555-666666666666",
        "agents",
    );
    let (free_link, free_old, free_tmp, free_record) = seed(
        rels[0],
        committed_links[0].1,
        "33333333-4444-4555-8666-777777777777",
        "claude",
    );
    // windows: an owner's rename isn't stopped by a read-only dir there, so a held handle stops it
    #[cfg(unix)]
    std::fs::set_permissions(
        worktree.join(".agents/skills"),
        std::os::unix::fs::PermissionsExt::from_mode(0o555),
    )
    .expect("make the agents dir read-only");
    // WHY: a handle without FILE_SHARE_DELETE (share read 0x1, read and write 0x3) makes a rename or delete
    // of that path fail; backup semantics (0x0200_0000) and the reparse point (0x0020_0000) open the link itself.
    #[cfg(windows)]
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        let old = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1)
            .open(&held_old)
            .expect("hold the set-aside stub");
        let tmp = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x3)
            .custom_flags(0x0200_0000 | 0x0020_0000)
            .open(&free_tmp)
            .expect("hold the temp link");
        (old, tmp)
    };
    j.call(
        &client,
        Request::RestoreSkills {
            project_path: Some(worktree.display().to_string()),
            scope: SkillScope::Project,
        },
    )
    .await
    .expect("restore while the swap is held");
    let present = |p: &Path| std::fs::symlink_metadata(p).is_ok();
    let while_held = json!({
        "linkEmpty": !present(&held_link),
        "stubAside": present(&held_old),
        "tmpKept": linked(&held_tmp),
        "recordKept": present(&held_record),
        "otherLinked": linked(&free_link),
    });
    #[cfg(windows)]
    assert!(
        linked(&free_link) && present(&free_tmp) && present(&free_record),
        "a stub that went back while its temp link is held keeps that link's record"
    );
    #[cfg(unix)]
    std::fs::set_permissions(
        worktree.join(".agents/skills"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .expect("make the agents dir writable again");
    #[cfg(windows)]
    drop(held);
    j.call(
        &client,
        Request::RestoreSkills {
            project_path: Some(worktree.display().to_string()),
            scope: SkillScope::Project,
        },
    )
    .await
    .expect("restore once the swap is free");
    let leftovers: Vec<bool> = [
        &held_old,
        &held_tmp,
        &held_record,
        &free_old,
        &free_tmp,
        &free_record,
    ]
    .iter()
    .map(|p| present(p))
    .collect();
    j.guard(
        "a failed put-back keeps the stub's record and temp link, and the next sweep puts it back and drops them",
        while_held
            == json!({ "linkEmpty": true, "stubAside": true, "tmpKept": true, "recordKept": true, "otherLinked": true })
            && loadable(&worktree)
            && leftovers.iter().all(|p| !p),
        json!({ "whileHeld": while_held, "loadable": loadable(&worktree), "leftovers": leftovers }),
    );

    j.step("a worktree with committed links moves and drops a skill");

    j.call(
        &client,
        Request::ArchiveWorkstream {
            id: ws_id.clone(),
            skip_scripts: true,
        },
    )
    .await
    .expect("archive the workstream");
    let moved_to = sandbox.root.join("moved-worktree");
    j.alias(moved_to.display().to_string(), "$MOVED");
    let restored = j
        .call(
            &client,
            Request::RestoreWorkstream {
                id: ws_id.clone(),
                target: Some(moved_to.display().to_string()),
            },
        )
        .await
        .expect("restore the workstream elsewhere");
    let moved = std::path::PathBuf::from(text(&restored, "/item/worktreePath"));
    let (made, cli_dirty, app) = (loadable(&moved), git_dirty(&moved), app_dirty(&ws_id).await);
    j.guard(
        "a worktree restored to another path still loads its committed links, and git status stays clean",
        moved != worktree && made && cli_dirty.is_empty() && app.is_empty(),
        json!({ "moved": moved != worktree, "loadable": made, "gitStatus": cli_dirty, "appStatus": app }),
    );

    let moved_gone = moved.join(".claude/skills/gone");
    remove_symlink(&moved_gone).expect("unlink gone");
    sandbox.git(&moved, &["checkout", "--", ".claude/skills/gone"]);
    let lookalike =
        moved.join(".claude/skills/.committed.old-44444444-5555-4666-8777-888888888888");
    std::fs::write(&lookalike, "my notes\n").expect("write the person's lookalike");
    let gone_stubbed = is_file(&moved_gone);
    j.call(
        &client,
        Request::RemoveSkill {
            project_path: Some(moved.display().to_string()),
            scope: SkillScope::Project,
            name: "committed".into(),
        },
    )
    .await
    .expect("remove the committed skill");
    let mut removal = git_dirty(&moved);
    removal.sort();
    let unlinked = rels
        .iter()
        .all(|rel| std::fs::symlink_metadata(moved.join(rel)).is_err());
    let lookalike_kept = std::fs::read_to_string(&lookalike).is_ok_and(|t| t == "my notes\n");
    let gone_linked = linked(&moved_gone);
    j.guard(
        "removing a relinked committed skill shows its links as deleted in git status, links another stub at its end, and keeps the person's lookalike file",
        unlinked
            && rels
                .iter()
                .all(|rel| removal.contains(&format!(" D {rel}")))
            && gone_stubbed
            && gone_linked
            && lookalike_kept,
        json!({
            "unlinked": unlinked,
            "gitStatus": removal,
            "otherStub": [gone_stubbed, gone_linked],
            "lookalikeKept": lookalike_kept,
        }),
    );
    let _ = std::fs::remove_file(&lookalike);

    j.step("an update reports the committed links it leaves");
    let moved_project = moved.display().to_string();
    let mut update_steps = async |name: &str| -> Vec<Value> {
        let preview = j
            .call(
                &client,
                Request::PreviewSkillUpdate {
                    project_path: Some(moved_project.clone()),
                    scope: SkillScope::Project,
                    name: name.into(),
                },
            )
            .await
            .expect("preview the committed skill's update");
        j.call(
            &client,
            install_request(
                &moved_project,
                &text(&preview, "/token"),
                SkillScope::Project,
                &[],
            ),
        )
        .await
        .ok()
        .and_then(|report| report.pointer("/steps").and_then(Value::as_array).cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.pointer("/kind") == Some(&json!("link")))
        .collect()
    };
    let link_step = |steps: &[Value], hint: &str| -> Value {
        let detail = steps
            .first()
            .and_then(|s| s.pointer("/detail"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        json!({
            "status": steps.first().and_then(|s| s.pointer("/status")),
            "hinted": hint.is_empty() && detail.is_empty() || !hint.is_empty() && detail.contains(hint),
        })
    };
    remove_symlink(&moved_gone).expect("delete the committed gone link");
    let deleted = update_steps("gone").await;
    let newline_steps = update_steps("newline").await;
    let moved_mine = moved.join(".claude/skills/mine");
    remove_symlink(&moved_mine).expect("unlink mine");
    sandbox.git(&moved, &["checkout", "--", ".claude/skills/mine"]);
    let moved_journal = std::path::PathBuf::from(
        sandbox
            .git(&moved, &["rev-parse", "--absolute-git-dir"])
            .trim(),
    )
    .join("hyprlayer-links");
    let _ = std::fs::remove_dir(&moved_journal);
    std::fs::write(&moved_journal, "not a dir\n").expect("block the swap journal");
    let failed = update_steps("mine").await;
    std::fs::remove_file(&moved_journal).expect("unblock the swap journal");
    let repaired = update_steps("mine").await;
    let reported = json!({
        "deleted": link_step(&deleted, "`git checkout -- .claude/skills/gone`"),
        "otherBytes": link_step(&newline_steps, "Committing that link again"),
        "repairFailed": link_step(&failed, "linking .claude/skills/mine failed"),
        "repaired": link_step(&repaired, ""),
    });
    j.guard(
        "an update's link steps say done only for links that are there, and why it left the others",
        reported
            == json!({
                "deleted": { "status": "skipped", "hinted": true },
                "otherBytes": { "status": "skipped", "hinted": true },
                "repairFailed": { "status": "failed", "hinted": true },
                "repaired": { "status": "done", "hinted": true },
            })
            && linked(&moved_mine)
            && std::fs::symlink_metadata(&moved_gone).is_err(),
        json!({ "steps": reported, "mineLinked": linked(&moved_mine), "goneLeftDeleted": std::fs::symlink_metadata(&moved_gone).is_err() }),
    );

    j.step("nothing of the person's beside a skill link is deleted or replaced");
    let restore_project = async |j: &mut Journey, dir: &Path| {
        let _ = j
            .call(
                &client,
                Request::RestoreSkills {
                    project_path: Some(dir.display().to_string()),
                    scope: SkillScope::Project,
                },
            )
            .await;
    };
    let unreadable = sandbox.fixture_repo(
        "unreadable",
        &[("README.md", "# app\n"), ("Makefile", "all:\n")],
    );
    write_skill(&unreadable.join(".agents/hyprlayer/skills/kept"), "kept");
    write_project_lock(&unreadable, &[("kept", &["claude"])]);
    symlink(
        "../../..",
        unreadable.join(".agents/hyprlayer/skills/.hyprlayer-swaps"),
    )
    .expect("commit a journal-named symlink to the checkout");
    sandbox.git(&unreadable, &["add", "--all"]);
    sandbox.git(
        &unreadable,
        &["commit", "--quiet", "--message", "Add a skill"],
    );
    std::fs::write(unreadable.join("notes.md"), "my notes\n").expect("untracked notes");
    sandbox.git(
        &unreadable,
        &["config", "core.repositoryformatversion", "1"],
    );
    sandbox.git(
        &unreadable,
        &["config", "extensions.relativeWorktrees", "true"],
    );
    let git2_opens = git2::Repository::open(&unreadable).is_ok();
    restore_project(&mut j, &unreadable).await;
    let survivors: Vec<bool> = ["README.md", "Makefile", "notes.md", ".git"]
        .iter()
        .map(|f| std::fs::symlink_metadata(unreadable.join(f)).is_ok())
        .collect();
    j.guard(
        "a checkout git2 can't open keeps no journal, so a committed journal symlink deletes nothing",
        !git2_opens && survivors.iter().all(|kept| *kept),
        json!({ "git2Opens": git2_opens, "kept": survivors }),
    );

    let cased = sandbox.fixture_repo("cased", &[("README.md", "# app\n")]);
    for folder in ["flagged", "filed"] {
        write_skill(&cased.join(".agents/hyprlayer/skills").join(folder), folder);
    }
    sandbox.git(&cased, &["add", "--all"]);
    let cased_text = |folder: &str| format!("../../.agents/hyprlayer/skills/{folder}");
    let add_entry = |dir: &Path, mode: &str, rel: &str, body: &str| {
        std::fs::write(&link_text, body).expect("write the entry text");
        let blob = sandbox.git(
            dir,
            &["hash-object", "-w", &link_text.display().to_string()],
        );
        sandbox.git(
            dir,
            &[
                "-c",
                "core.ignorecase=false",
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("{mode},{},{rel}", blob.trim()),
            ],
        );
    };
    add_entry(
        &cased,
        "120000",
        ".Claude/skills/flagged",
        &cased_text("flagged"),
    );
    add_entry(
        &cased,
        "120000",
        ".claude/skills/flagged",
        &cased_text("flagged"),
    );
    add_entry(
        &cased,
        "120000",
        ".Claude/skills/filed",
        &cased_text("filed"),
    );
    add_entry(
        &cased,
        "100644",
        ".claude/skills/filed",
        &cased_text("filed"),
    );
    sandbox.git(&cased, &["commit", "--quiet", "--message", "Two spellings"]);
    sandbox.git(&cased, &["config", "core.symlinks", "false"]);
    sandbox.git(
        &cased,
        &[
            "-c",
            "core.ignorecase=false",
            "checkout",
            "--",
            ".claude/skills",
        ],
    );
    sandbox.git(
        &cased,
        &[
            "-c",
            "core.ignorecase=false",
            "update-index",
            "--skip-worktree",
            "--",
            ".claude/skills/flagged",
        ],
    );
    let case_sensitive = !cased.join(".CLAUDE").exists();
    if case_sensitive {
        symlink(".claude", cased.join(".Claude")).expect("spell .claude twice");
    }
    restore_project(&mut j, &cased).await;
    let untouched = |folder: &str| {
        let link = cased.join(".claude/skills").join(folder);
        std::fs::symlink_metadata(&link).is_ok_and(|m| m.is_file())
            && std::fs::read_to_string(&link).ok() == Some(cased_text(folder))
    };
    let kept = json!({ "flagged": untouched("flagged"), "filed": untouched("filed") });
    j.guard(
        "a link path another index spelling flags or tracks as a file stays the person's file",
        kept == json!({ "flagged": true, "filed": true }),
        json!({ "kept": kept }),
    );

    let variants = sandbox.fixture_repo("variants", &[("README.md", "# app\n")]);
    let dir = variants.join(".claude/skills");
    std::fs::create_dir_all(&dir).expect("create the link dir");
    for folder in ["locked", "hint", "distinct", "Kelvin"] {
        write_skill(
            &variants.join(".agents/hyprlayer/skills").join(folder),
            folder,
        );
        std::fs::write(dir.join(folder), cased_text(folder)).expect("write the stub");
    }
    write_project_lock(&variants, &[("locked", &["claude"]), ("hint", &["claude"])]);
    sandbox.git(&variants, &["add", "--all"]);
    add_entry(
        &variants,
        "120000",
        ".claude/skills/LOCKED",
        &cased_text("LOCKED"),
    );
    sandbox.git(
        &variants,
        &[
            "update-index",
            "--force-remove",
            "--",
            ".claude/skills/locked",
        ],
    );
    sandbox.git(
        &variants,
        &[
            "update-index",
            "--skip-worktree",
            "--",
            ".claude/skills/LOCKED",
        ],
    );
    add_entry(
        &variants,
        "120000",
        ".claude/skills/hint",
        &cased_text("hint"),
    );
    add_entry(&variants, "100644", ".claude/skills/HINT", "tracked file");
    add_entry(
        &variants,
        "120000",
        ".claude/skills/distinct",
        &cased_text("distinct"),
    );
    add_entry(
        &variants,
        "100644",
        ".CLAUDE/skills/distinct",
        "tracked file",
    );
    add_entry(
        &variants,
        "120000",
        ".claude/skills/Kelvin",
        &cased_text("Kelvin"),
    );
    add_entry(&variants, "100644", ".claude/skills/Kelvin", "tracked file");
    sandbox.git(&variants, &["config", "core.symlinks", "false"]);
    let ascii_alias = dir.join("LOCKED").is_file();
    let unicode_alias = dir.join("Kelvin").is_file();
    if !ascii_alias {
        let separate = variants.join(".CLAUDE/skills");
        std::fs::create_dir_all(&separate).expect("create a distinct link dir");
        std::fs::write(separate.join("distinct"), "tracked file").expect("write the distinct file");
    }
    let variants_report = j
        .call(
            &client,
            Request::RestoreSkills {
                project_path: Some(variants.display().to_string()),
                scope: SkillScope::Project,
            },
        )
        .await
        .expect("restore case variants");
    let hint = |folder: &str, fragment: &str| {
        variants_report["entries"]
            .as_array()
            .is_some_and(|entries| {
                entries.iter().any(|e| {
                    e["name"] == folder
                        && e["detail"].as_str().is_some_and(|d| d.contains(fragment))
                })
            })
    };
    let locked_kept = !ascii_alias
        || (is_file(&dir.join("locked"))
            && std::fs::read_to_string(dir.join("locked")).ok() == Some(cased_text("locked"))
            && hint("locked", "skip-worktree"));
    let refusal_explained = !ascii_alias
        || (hint("hint", "tracks .claude/skills/HINT as a file")
            && !hint("hint", "symlink on the way"));
    let distinct_linked = ascii_alias
        || (linked(&dir.join("distinct"))
            && std::fs::read_to_string(variants.join(".CLAUDE/skills/distinct"))
                .as_deref()
                .ok()
                == Some("tracked file"));
    let unicode_kept = !unicode_alias
        || (is_file(&dir.join("Kelvin"))
            && std::fs::read_to_string(dir.join("Kelvin")).ok() == Some(cased_text("Kelvin")));
    j.guard(
        "Restore respects the volume's path spelling and explains why it kept a tracked file",
        locked_kept && refusal_explained && distinct_linked && unicode_kept,
        json!({
            "flaggedLockKept": locked_kept,
            "refusalExplained": refusal_explained,
            "distinctLinked": distinct_linked,
            "unicodeKept": unicode_kept,
        }),
    );

    let renamed = sandbox.fixture_repo("renamed", &[("README.md", "# app\n")]);
    write_skill(&renamed.join(".agents/hyprlayer/skills/renamed"), "renamed");
    add_entry(
        &renamed,
        "120000",
        ".claude/skills/renamed",
        &cased_text("renamed"),
    );
    sandbox.git(&renamed, &["config", "core.symlinks", "false"]);
    let renamed_dir = renamed.join(".claude/skills");
    std::fs::create_dir_all(&renamed_dir).expect("create the link dir");
    let renamed_link = renamed_dir.join("Renamed");
    std::fs::write(&renamed_link, cased_text("renamed")).expect("write the case-renamed stub");
    let resolves = renamed_dir.join("renamed").exists();
    restore_project(&mut j, &renamed).await;
    let follows_volume = if resolves {
        linked(&renamed_link)
    } else {
        is_file(&renamed_link) && !renamed_dir.join("renamed").exists()
    };
    j.guard(
        "a case-renamed stub is repaired where both spellings resolve to it",
        follows_volume,
        json!({ "followsVolume": follows_volume }),
    );

    let torn = sandbox.fixture_repo("torn", &[("README.md", "# app\n")]);
    let torn_journal = torn.join(".git/hyprlayer-links");
    std::fs::create_dir_all(&torn_journal).expect("create the journal");
    std::fs::write(torn_journal.join("notes.txt"), "mine\n").expect("a non-record");
    let torn_skills = torn.join(".claude/skills");
    let torn_ids = [
        ("", "11111111-2222-4333-8444-555555555555"),
        ("claude x", "22222222-2222-4333-8444-555555555555"),
    ];
    for (body, id) in torn_ids {
        std::fs::write(torn_journal.join(id), body).expect("a torn record");
        for side in ["tmp", "old"] {
            write_skill(&torn_skills.join(format!(".x.{side}-{id}")), "x");
        }
    }
    std::fs::write(torn_skills.join(".x.old-notes"), "mine\n").expect("a lookalike");
    restore_project(&mut j, &torn).await;
    let mut torn_left: Vec<String> = std::fs::read_dir(&torn_skills)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    torn_left.sort();
    let journal_left: Vec<String> = std::fs::read_dir(&torn_journal)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    j.guard(
        "a torn record's swap is cleared by its id, and nothing else in the journal or beside links goes",
        torn_left == [".x.old-notes"] && journal_left == ["notes.txt"],
        json!({ "besideLinks": torn_left, "journal": journal_left }),
    );

    let batched = sandbox.fixture_repo("batched", &[("README.md", "# app\n")]);
    let batch_dir = batched.join(".git/hyprlayer-links");
    let batched_skills = batched.join(".claude/skills");
    std::fs::create_dir_all(&batch_dir).expect("create the journal");
    std::fs::create_dir_all(&batched_skills).expect("create the link dir");
    let manifest = batch_dir.join("33333333-2222-4333-8444-555555555555.links");
    let part = batch_dir.join("44444444-2222-4333-8444-555555555555.links.part");
    let ids = [
        ("first", "55555555-2222-4333-8444-555555555555"),
        ("second", "66666666-2222-4333-8444-555555555555"),
    ];
    let contents: String = ids
        .iter()
        .map(|(folder, id)| format!("{id} claude {folder} link\n"))
        .collect();
    std::fs::write(&manifest, contents).expect("write a published batch");
    std::fs::write(&part, "incomplete").expect("write an unpublished batch");
    for (folder, id) in ids {
        std::fs::write(
            batched_skills.join(format!(".{folder}.old-{id}")),
            cased_text(folder),
        )
        .expect("set the stub aside");
        symlink(
            cased_text(folder),
            batched_skills.join(format!(".{folder}.tmp-{id}")),
        )
        .expect("make the temp link");
    }
    let bystander = batched_skills.join(".mine.old-77777777-2222-4333-8444-555555555555");
    std::fs::write(&bystander, "mine").expect("write a lookalike");
    restore_project(&mut j, &batched).await;
    let batch_cleared = !manifest.exists()
        && !part.exists()
        && std::fs::read_dir(&batched_skills)
            .expect("read link dir")
            .count()
            == 3
        && ids.iter().all(|(folder, _)| {
            std::fs::read_to_string(batched_skills.join(folder)).ok() == Some(cased_text(folder))
        })
        && std::fs::read_to_string(&bystander).as_deref().ok() == Some("mine");
    j.guard(
        "a published batch puts back set-aside stubs and leaves unrelated files alone",
        batch_cleared,
        json!({ "cleared": batch_cleared }),
    );

    let cleared = sandbox.fixture_repo("cleared", &[("README.md", "# app\n")]);
    let cleared_rels = [".claude/skills/cleared", ".agents/skills/cleared"];
    write_skill(&cleared.join(".agents/hyprlayer/skills/cleared"), "cleared");
    write_project_lock(&cleared, &[("cleared", &["claude", "agents"])]);
    sandbox.git(&cleared, &["add", ".agents/hyprlayer"]);
    add_entry(&cleared, "120000", cleared_rels[0], &cased_text("cleared"));
    add_entry(
        &cleared,
        "120000",
        cleared_rels[1],
        "../hyprlayer/skills/cleared",
    );
    sandbox.git(&cleared, &["commit", "--quiet", "--message", "Links"]);
    let cleared_alias = sandbox.root.join("cleared-alias");
    symlink(&cleared, &cleared_alias).expect("link to the checkout");
    let cleared_report = j
        .call(
            &client,
            Request::RestoreSkills {
                project_path: Some(cleared_alias.display().to_string()),
                scope: SkillScope::Project,
            },
        )
        .await
        .expect("restore after both link dirs were deleted");
    let stays_deleted = cleared_rels
        .iter()
        .all(|rel| std::fs::symlink_metadata(cleared.join(rel)).is_err());
    let deletion_explained = text(&cleared_report, "/entries/0/outcome") == "skipped"
        && cleared_rels.iter().all(|rel| {
            text(&cleared_report, "/entries/0/detail").contains(&format!("`git checkout -- {rel}`"))
        });
    j.guard(
        "Restore leaves committed links deleted along with their folders, and says why",
        stays_deleted && deletion_explained,
        json!({ "staysDeleted": stays_deleted, "explained": deletion_explained }),
    );

    let single = sandbox.fixture_repo("single", &[("README.md", "# app\n")]);
    write_skill(&single.join(".agents/hyprlayer/skills/single"), "single");
    write_project_lock(&single, &[("single", &["claude", "agents"])]);
    add_entry(
        &single,
        "120000",
        ".claude/skills/single",
        &cased_text("single"),
    );
    std::fs::create_dir_all(single.join(".claude/skills")).expect("create the link dir");
    symlink("../.claude/skills", single.join(".agents/skills"))
        .expect("one skills dir for both agents");
    let single_report = j
        .call(
            &client,
            Request::RestoreSkills {
                project_path: Some(single.display().to_string()),
                scope: SkillScope::Project,
            },
        )
        .await
        .expect("restore a deleted link in a shared dir");
    let hints = text(&single_report, "/entries/0/detail")
        .matches("`git checkout -- .claude/skills/single`")
        .count();
    j.guard(
        "Restore explains a link both agents share once",
        hints == 1,
        json!({ "hints": hints }),
    );

    let aliased = sandbox.fixture_repo("aliased", &[("README.md", "# app\n")]);
    let reversed = sandbox.fixture_repo("reversed", &[("README.md", "# app\n")]);
    for (dir, rel, target, alias, alias_target) in [
        (
            &aliased,
            ".claude/skills/shared",
            "../../.agents/hyprlayer/skills/shared",
            ".agents/skills",
            "../.claude/skills",
        ),
        (
            &reversed,
            ".agents/skills/shared",
            "../hyprlayer/skills/shared",
            ".claude/skills",
            "../.agents/skills",
        ),
    ] {
        write_skill(&dir.join(".agents/hyprlayer/skills/shared"), "shared");
        write_project_lock(dir, &[("shared", &["claude", "agents"])]);
        sandbox.git(dir, &["add", ".agents/hyprlayer"]);
        std::fs::write(&link_text, target).expect("write the link text");
        let blob = sandbox.git(
            dir,
            &["hash-object", "-w", &link_text.display().to_string()],
        );
        sandbox.git(
            dir,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{},{rel}", blob.trim()),
            ],
        );
        sandbox.git(
            dir,
            &["commit", "--quiet", "--message", "A committed skill"],
        );
        sandbox.git(dir, &["config", "core.symlinks", "false"]);
        sandbox.git(dir, &["checkout", "--", rel]);
        let alias = dir.join(alias);
        std::fs::create_dir_all(alias.parent().expect("alias parent")).expect("alias parent");
        symlink(alias_target, &alias).expect("one skills dir for both agents");
    }
    let shared_update =
        async |j: &mut Journey, dir: &Path, name: &str| -> Result<Vec<Value>, String> {
            let project = dir.display().to_string();
            let preview = j
                .call(
                    &client,
                    Request::PreviewSkillUpdate {
                        project_path: Some(project.clone()),
                        scope: SkillScope::Project,
                        name: name.into(),
                    },
                )
                .await
                .map_err(|e| e.code.clone())?;
            j.call(
                &client,
                install_request(
                    &project,
                    &text(&preview, "/token"),
                    SkillScope::Project,
                    &[],
                ),
            )
            .await
            .map_err(|e| e.message.clone())
            .map(|report| {
                let mut steps: Vec<Value> = report
                    .pointer("/steps")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|s| s.pointer("/kind") == Some(&json!("link")))
                    .map(|s| json!([s.pointer("/target"), s.pointer("/status")]))
                    .collect();
                steps.sort_by_key(Value::to_string);
                steps
            })
        };
    let both_done = json!([["agents", "done"], ["claude", "done"]]);
    let aliased_steps = shared_update(&mut j, &aliased, "shared").await;
    let reversed_steps = shared_update(&mut j, &reversed, "shared").await;
    let loads = |dir: &Path| {
        [
            ".claude/skills/shared/SKILL.md",
            ".agents/skills/shared/SKILL.md",
        ]
        .iter()
        .all(|f| std::fs::read_to_string(dir.join(f)).is_ok())
    };
    let changed = |dir: &Path, rel: &str| {
        sandbox
            .git(dir, &["status", "--porcelain", "--", rel])
            .trim()
            .to_string()
    };
    j.guard(
        "an update in one skills dir shared by both agents reports both links done and leaves the committed link clean in git status",
        aliased_steps.as_ref().ok() == both_done.as_array()
            && reversed_steps.as_ref().ok() == both_done.as_array()
            && loads(&aliased)
            && loads(&reversed)
            && changed(&aliased, ".claude/skills/shared").is_empty()
            && changed(&reversed, ".agents/skills/shared").is_empty(),
        json!({
            "aliased": aliased_steps,
            "reversed": reversed_steps,
            "loads": [loads(&aliased), loads(&reversed)],
            "changed": [changed(&aliased, ".claude/skills/shared"), changed(&reversed, ".agents/skills/shared")],
        }),
    );
    let removed = j
        .call(
            &client,
            Request::RemoveSkill {
                project_path: Some(aliased.display().to_string()),
                scope: SkillScope::Project,
                name: "shared".into(),
            },
        )
        .await;
    j.guard(
        "removing a skill from one skills dir shared by both agents succeeds",
        removed.is_ok() && !aliased.join(".agents/hyprlayer/skills/shared").exists(),
        json!({ "removed": removed.as_ref().err().map(|e| e.code.clone()) }),
    );

    let agents_text = |folder: &str| format!("../hyprlayer/skills/{folder}");
    let tracked = |name: &str, targets: &[&str], entries: &[(&str, &str, &str)]| {
        let dir = sandbox.fixture_repo(name, &[("README.md", "# app\n")]);
        write_skill(&dir.join(".agents/hyprlayer/skills").join(name), name);
        write_project_lock(&dir, &[(name, targets)]);
        sandbox.git(&dir, &["add", ".agents/hyprlayer"]);
        entries
            .iter()
            .for_each(|(mode, rel, body)| add_entry(&dir, mode, rel, body));
        sandbox.git(
            &dir,
            &["commit", "--quiet", "--message", "A committed skill"],
        );
        sandbox.git(&dir, &["config", "core.symlinks", "false"]);
        dir
    };
    let skip_worktree = |dir: &Path, rel: &str| {
        sandbox.git(dir, &["update-index", "--skip-worktree", "--", rel]);
    };
    let real_folder = |dir: &Path, alias: &str, target: &str| {
        let alias = dir.join(alias);
        let parent = alias.parent().expect("alias parent");
        std::fs::create_dir_all(parent).expect("alias parent");
        let real = parent.join(target);
        std::fs::create_dir_all(&real).expect("create the real folder");
        (
            alias.clone(),
            std::fs::canonicalize(real).expect("the real folder"),
        )
    };
    let skills_link = |dir: &Path, alias: &str, target: &str| {
        let (alias, _) = real_folder(dir, alias, target);
        symlink(target, &alias).expect("link the skills folder");
    };
    let skills_junction = |dir: &Path, alias: &str, target: &str| {
        let (alias, real) = real_folder(dir, alias, target);
        let real = real.display().to_string().replace(r"\\?\", "");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([alias.display().to_string().replace('/', "\\"), real])
            .output()
            .expect("run mklink");
        assert!(made.status.success(), "mklink failed: {made:?}");
    };
    let details = async |j: &mut Journey, dir: &Path| {
        let report = j
            .call(
                &client,
                Request::RestoreSkills {
                    project_path: Some(dir.display().to_string()),
                    scope: SkillScope::Project,
                },
            )
            .await
            .expect("restore a project's skills");
        text(&report, "/entries/0/detail")
    };
    let mut shared_links = BTreeMap::new();
    let mut told = false;
    for (name, alias, target, real, body) in [
        (
            "bothclaude",
            ".agents/skills",
            "../.claude/skills",
            ".claude/skills",
            cased_text("bothclaude"),
        ),
        (
            "bothagents",
            ".claude/skills",
            "../.agents/skills",
            ".agents/skills",
            agents_text("bothagents"),
        ),
        (
            "onlyagents",
            ".agents/skills",
            "../.claude/skills",
            ".claude/skills",
            cased_text("onlyagents"),
        ),
        (
            "onlyclaude",
            ".claude/skills",
            "../.agents/skills",
            ".agents/skills",
            agents_text("onlyclaude"),
        ),
    ] {
        let rels = [
            format!(".claude/skills/{name}"),
            format!(".agents/skills/{name}"),
        ];
        let texts = [cased_text(name), agents_text(name)];
        let both = name.starts_with("both");
        let entries: Vec<(&str, &str, &str)> = rels
            .iter()
            .zip(&texts)
            .filter(|(rel, _)| both || rel.starts_with(alias))
            .map(|(rel, text)| ("120000", rel.as_str(), text.as_str()))
            .collect();
        let dir = tracked(name, &["claude", "agents"], &entries);
        if both && cfg!(windows) {
            skills_junction(&dir, alias, target);
        } else {
            skills_link(&dir, alias, target);
        }
        let link = dir.join(real).join(name);
        if both {
            std::fs::write(&link, &body).expect("write the stub");
        }
        let detail = details(&mut j, &dir).await;
        if name == "bothagents" {
            let loads = dir.join(alias).join(name).join("SKILL.md").is_file();
            told = loads != detail.contains(".claude/skills is reached through a junction");
        }
        let restored = linked(&link) && linked(&dir.join(alias));
        remove_symlink(&link).unwrap_or_default();
        if both {
            std::fs::write(&link, &body).expect("write the stub again");
        }
        let steps = shared_update(&mut j, &dir, name).await;
        shared_links.insert(
            name,
            json!({ "restored": restored, "updated": linked(&link), "steps": steps }),
        );
    }
    j.guard(
        "a skill committed under one folder or both is linked in the real folder where the other is the person's link to it",
        shared_links.values().all(|v| {
            v["restored"] == true && v["updated"] == true && v.pointer("/steps/Ok") == Some(&both_done)
        }),
        json!(shared_links),
    );
    j.guard(
        "Restore says so where a skill doesn't load through the person's junction",
        told,
        json!({ "told": told }),
    );

    let reasons = tracked(
        "reasons",
        &["claude", "agents"],
        &[
            ("120000", ".claude/skills/reasons", &cased_text("reasons")),
            ("120000", ".agents/skills/reasons", &agents_text("reasons")),
        ],
    );
    skills_link(&reasons, ".agents/skills", "../.claude/skills");
    skip_worktree(&reasons, ".claude/skills/reasons");
    let reasons_detail = details(&mut j, &reasons).await;
    let both_reasons = reasons_detail.contains("marks .claude/skills/reasons skip-worktree")
        && reasons_detail.contains(".agents/skills isn't a plain folder");
    let folder_safe = !reasons_detail.contains("git checkout -- .agents/skills/reasons");
    j.guard(
        "Restore gives each folder's own reason, and never a checkout that would replace the person's folder link",
        both_reasons && folder_safe && linked(&reasons.join(".agents/skills")),
        json!({ "bothReasons": both_reasons, "folderSafe": folder_safe }),
    );

    let recased = tracked(
        "recased",
        &["claude"],
        &[("120000", ".Claude/skills/recased", &cased_text("recased"))],
    );
    skip_worktree(&recased, ".Claude/skills/recased");
    let recased_leaf = tracked(
        "recasedleaf",
        &["claude"],
        &[(
            "120000",
            ".claude/skills/RecasedLeaf",
            &cased_text("RecasedLeaf"),
        )],
    );
    let recased_detail = details(&mut j, &recased).await;
    let leaf_detail = details(&mut j, &recased_leaf).await;
    let recased_follows = if ascii_alias {
        std::fs::symlink_metadata(recased.join(".claude/skills/recased")).is_err()
            && recased_detail.contains("marks .Claude/skills/recased skip-worktree")
            && std::fs::symlink_metadata(recased_leaf.join(".claude/skills/recasedleaf")).is_err()
            && leaf_detail.contains("`git checkout -- .claude/skills/RecasedLeaf`")
    } else {
        linked(&recased.join(".claude/skills/recased"))
            && linked(&recased_leaf.join(".claude/skills/recasedleaf"))
    };
    j.guard(
        "a deleted link indexed in another case stays deleted where the volume ignores case",
        recased_follows,
        json!({ "followsVolume": recased_follows }),
    );

    let mut behind = BTreeMap::new();
    for (name, mode, flagged) in [
        ("behindflag", "120000", true),
        ("behindfile", "100644", false),
        ("behindlink", "120000", false),
    ] {
        let rel = format!("shared/skills/{name}");
        let dir = tracked(name, &["claude"], &[(mode, &rel, &cased_text(name))]);
        skills_link(&dir, ".claude/skills", "../shared/skills");
        std::fs::write(dir.join(&rel), cased_text(name)).expect("write the tracked file");
        if flagged {
            skip_worktree(&dir, &rel);
        }
        let detail = details(&mut j, &dir).await;
        behind.insert(
            name,
            json!({ "linked": linked(&dir.join(&rel)), "explained": detail.contains(&rel) }),
        );
    }
    j.guard(
        "Restore keeps a flagged entry or a tracked file behind the person's folder link, and links a plain stub there",
        behind["behindflag"] == json!({ "linked": false, "explained": true })
            && behind["behindfile"] == json!({ "linked": false, "explained": true })
            && behind["behindlink"]["linked"] == true,
        json!(behind),
    );

    let mut cleared = BTreeMap::new();
    for (name, shared) in [
        ("clearedplain", "shared"),
        ("clearedaccent", "geteilt-\u{00df}"),
    ] {
        let rel = format!("{shared}/skills/{name}");
        let dir = tracked(name, &["claude"], &[("120000", &rel, &cased_text(name))]);
        std::fs::create_dir_all(dir.join(shared)).expect("create the shared folder");
        symlink(shared, dir.join(".claude")).expect("link .claude");
        let detail = details(&mut j, &dir).await;
        cleared.insert(
            name,
            json!({
                "stayedDeleted": std::fs::symlink_metadata(dir.join(&rel)).is_err(),
                "explained": detail.contains(&format!("{rel} is deleted in this checkout")),
            }),
        );
    }
    j.guard(
        "Restore leaves a deleted skills folder's committed links deleted where .claude is the person's link",
        cleared
            .values()
            .all(|v| *v == json!({ "stayedDeleted": true, "explained": true })),
        json!(cleared),
    );

    let live = tracked("live", &["claude"], &[]);
    let (live_journal, live_skills) = (
        live.join(".git/hyprlayer-links"),
        live.join(".claude/skills"),
    );
    std::fs::create_dir_all(&live_journal).expect("create the journal");
    std::fs::create_dir_all(&live_skills).expect("create the link dir");
    let live_manifest = live_journal.join("88888888-2222-4333-8444-555555555555.links");
    std::fs::write(
        &live_manifest,
        "99999999-2222-4333-8444-555555555555 claude live link\n",
    )
    .expect("write a manifest");
    let owner = std::fs::File::options()
        .read(true)
        .write(true)
        .open(&live_manifest)
        .expect("open the manifest");
    owner
        .lock()
        .expect("hold the manifest as a live server does");
    restore_project(&mut j, &live).await;
    let live_kept = live_manifest.exists();
    drop(owner);
    restore_project(&mut j, &live).await;
    let dead_swept = !live_manifest.exists();
    j.guard(
        "a sweep leaves the manifest another live server holds, and clears it once that server is gone",
        live_kept && dead_swept,
        json!({ "liveKept": live_kept, "deadSwept": dead_swept }),
    );

    let unjournaled = sandbox.fixture_repo("unjournaled", &[("README.md", "# app\n")]);
    write_skill(&unjournaled.join(".agents/hyprlayer/skills/loose"), "loose");
    write_project_lock(&unjournaled, &[("loose", &["claude"])]);
    sandbox.git(&unjournaled, &["add", "--all"]);
    sandbox.git(&unjournaled, &["commit", "--quiet", "--message", "A skill"]);
    let loose = unjournaled.join(".claude/skills/loose");
    std::fs::create_dir_all(loose.parent().expect("link dir")).expect("link dir");
    std::fs::write(&loose, "../../.agents/hyprlayer/skills/loose").expect("an untracked text link");
    std::fs::write(unjournaled.join(".git/hyprlayer-links"), "blocked\n")
        .expect("block the journal");
    let loose_steps = shared_update(&mut j, &unjournaled, "loose").await;
    j.guard(
        "an update links an untracked text-file link where the journal can't be written",
        loose_steps.as_ref().ok() == json!([["claude", "done"]]).as_array()
            && std::fs::read_to_string(loose.join("SKILL.md")).is_ok(),
        json!({ "steps": loose_steps }),
    );

    let casefoo = tracked(
        "casefoo",
        &["claude"],
        &[("120000", ".claude/skills/CaseFoo", &cased_text("casefoo"))],
    );
    let casefoo_dir = casefoo.join(".claude/skills");
    std::fs::create_dir_all(&casefoo_dir).expect("create casefoo link dir");
    std::fs::write(casefoo_dir.join("CaseFoo"), cased_text("casefoo"))
        .expect("write the case-spelled stub");
    restore_project(&mut j, &casefoo).await;
    let casefoo_follows = if ascii_alias {
        linked(&casefoo_dir.join("CaseFoo"))
            && changed(&casefoo, ".claude/skills/CaseFoo").is_empty()
            && std::fs::read_to_string(casefoo_dir.join("CaseFoo/SKILL.md")).is_ok()
    } else {
        is_file(&casefoo_dir.join("CaseFoo")) && linked(&casefoo_dir.join("casefoo"))
    };
    j.guard(
        "a committed link differing only in case from its target is linked on a case-insensitive volume and left on a case-sensitive one",
        casefoo_follows,
        json!({ "followsVolume": casefoo_follows }),
    );

    let damaged = sandbox.fixture_repo("damaged", &[("README.md", "# app\n")]);
    let damaged_journal = damaged.join(".git/hyprlayer-links");
    let damaged_skills = damaged.join(".claude/skills");
    std::fs::create_dir_all(&damaged_journal).expect("create the journal");
    std::fs::create_dir_all(&damaged_skills).expect("create the link dir");
    let wiped = damaged_journal.join("aaaaaaaa-2222-4333-8444-555555555555.links");
    let partial = damaged_journal.join("bbbbbbbb-2222-4333-8444-555555555555.links");
    std::fs::write(&wiped, "corrupted by hand\n").expect("write a damaged manifest");
    std::fs::write(
        &partial,
        "cccccccc-2222-4333-8444-555555555555 claude second link\ndddddddd-2222-4333-8444-555555555555 claude\n",
    )
    .expect("write a partially damaged manifest");
    let damaged_ids = [
        ("first", "aaaaaaaa-2222-4333-8444-555555555555"),
        ("second", "cccccccc-2222-4333-8444-555555555555"),
        ("third", "dddddddd-2222-4333-8444-555555555555"),
        ("fourth", "ffffffff-2222-4333-8444-555555555555"),
    ];
    let read_only = damaged_journal.join(damaged_ids[3].1);
    std::fs::write(&read_only, "claude fourth link\n").expect("write a single record");
    let mut read_only_mode = std::fs::metadata(&read_only)
        .expect("read the record's mode")
        .permissions();
    read_only_mode.set_readonly(true);
    std::fs::set_permissions(&read_only, read_only_mode).expect("make the record read-only");
    for (folder, id) in damaged_ids {
        std::fs::write(
            damaged_skills.join(format!(".{folder}.old-{id}")),
            cased_text(folder),
        )
        .expect("set the stub aside");
        symlink(
            cased_text(folder),
            damaged_skills.join(format!(".{folder}.tmp-{id}")),
        )
        .expect("make the temp link");
    }
    let damaged_bystander = damaged_skills.join(".mine.old-eeeeeeee-2222-4333-8444-555555555555");
    std::fs::write(&damaged_bystander, "mine").expect("write a lookalike");
    restore_project(&mut j, &damaged).await;
    let damaged_cleared = !wiped.exists()
        && !partial.exists()
        && !read_only.exists()
        && std::fs::read_dir(&damaged_skills)
            .expect("read link dir")
            .count()
            == 5
        && damaged_ids.iter().all(|(folder, _)| {
            std::fs::read_to_string(damaged_skills.join(folder)).ok() == Some(cased_text(folder))
        })
        && std::fs::read_to_string(&damaged_bystander).as_deref().ok() == Some("mine");
    j.guard(
        "a damaged swap manifest or a read-only record recovers every swap and leaves unrelated files alone",
        damaged_cleared,
        json!({ "cleared": damaged_cleared }),
    );

    let dotclaude = tracked(
        "dotclaude",
        &["claude"],
        &[(
            "120000",
            ".claude/skills/dotclaude",
            &cased_text("dotclaude"),
        )],
    );
    std::fs::create_dir_all(dotclaude.join("real-claude/skills")).expect("create real-claude");
    symlink("real-claude", dotclaude.join(".claude")).expect("link .claude");
    let dotclaude_detail = details(&mut j, &dotclaude).await;
    let dotclaude_safe = dotclaude_detail.contains(".claude/skills isn't a plain folder")
        && !dotclaude_detail.contains("git checkout -- .claude/skills/dotclaude")
        && linked(&dotclaude.join(".claude"));
    let dotshared = tracked(
        "dotshared",
        &["claude", "agents"],
        &[(
            "120000",
            ".claude/skills/dotshared",
            &cased_text("dotshared"),
        )],
    );
    std::fs::create_dir_all(dotshared.join(".agents/skills")).expect("create .agents/skills");
    symlink(".agents", dotshared.join(".claude")).expect("link .claude to .agents");
    restore_project(&mut j, &dotshared).await;
    let dotshared_link = dotshared.join(".agents/skills/dotshared");
    let dotshared_restored = linked(&dotshared_link) && linked(&dotshared.join(".claude"));
    remove_symlink(&dotshared_link).unwrap_or_default();
    let dotshared_steps = shared_update(&mut j, &dotshared, "dotshared").await;
    let dotshared_updated = linked(&dotshared_link)
        && dotshared_steps.as_ref().ok() == both_done.as_array()
        && linked(&dotshared.join(".claude"));
    j.guard(
        "when .claude itself is a symlink, Restore never suggests a checkout that replaces it and links the real folder when shared",
        dotclaude_safe && dotshared_restored && dotshared_updated,
        json!({
            "hintSafe": dotclaude_safe,
            "sharedRestored": dotshared_restored,
            "sharedUpdated": dotshared_updated,
        }),
    );

    let nested = |name: &str, real: &Path, stub: bool| {
        let text = agents_text(name);
        let rel = format!("config/agents/skills/{name}");
        let entry = [("120000", rel.as_str(), text.as_str())];
        let committed = stub && real.is_relative();
        let dir = tracked(
            name,
            &["claude", "agents"],
            if committed { &entry } else { &[] },
        );
        let agents = dir.join(real);
        std::fs::create_dir_all(agents.parent().expect("parent of .agents"))
            .expect("create the folder .agents moves to");
        std::fs::rename(dir.join(".agents"), &agents).expect("move .agents");
        symlink(real, dir.join(".agents")).expect("link .agents");
        skills_link(&dir, ".claude/skills", "../.agents/skills");
        if stub {
            std::fs::write(agents.join("skills").join(name), &text).expect("write the stub");
        }
        dir
    };
    let nested_loads = |dir: &Path, name: &str| {
        let link = dir.join(".claude/skills").join(name);
        linked(&link) && link.join("SKILL.md").is_file()
    };
    let inside = Path::new("config/agents");
    let outside = sandbox.root.join("dotfiles");
    let (mut nested_restored, mut nested_stubs) = (Vec::new(), Vec::new());
    let (mut nested_updated, mut nested_installed) = (Vec::new(), Vec::new());
    for (name, real, stub) in [
        ("nestedin", inside, false),
        ("nestedinstub", inside, true),
        ("nestedout", &outside.join("agents"), false),
        ("nestedoutstub", &outside.join("agents-stub"), true),
    ] {
        let dir = nested(name, real, stub);
        restore_project(&mut j, &dir).await;
        let restored = nested_loads(&dir, name);
        if stub {
            nested_stubs.push(restored);
            continue;
        }
        nested_restored.push(restored);
        remove_symlink(dir.join(".claude/skills").join(name)).unwrap_or_default();
        let steps = shared_update(&mut j, &dir, name).await;
        nested_updated
            .push(steps.as_ref().ok() == both_done.as_array() && nested_loads(&dir, name));
        let project = dir.display().to_string();
        let shown = preview(&mut j, &client, &project, "tree/main/skills/other")
            .await
            .expect("preview a skill for a linked .agents");
        let token = text(&shown, "/token");
        let installed = install_with(&client, &project, &token, SkillScope::Project, &BOTH).await;
        nested_installed.push(installed.is_ok() && nested_loads(&dir, "other"));
    }
    j.guard(
        "when .agents is a symlink and .claude/skills links to its skills folder, Restore, Update and install make a link that loads",
        [&nested_restored, &nested_stubs, &nested_updated, &nested_installed]
            .into_iter()
            .flatten()
            .all(|ok| *ok),
        json!({
            "restored": nested_restored,
            "stubLinked": nested_stubs,
            "updated": nested_updated,
            "installed": nested_installed,
        }),
    );

    let shorty = tracked(
        "shorty",
        &["claude"],
        &[
            ("120000", ".claude/skills/shorty", &cased_text("shorty")),
            ("120000", "CLAUDE~1/skills/shorty", &cased_text("shorty")),
        ],
    );
    skip_worktree(&shorty, "CLAUDE~1/skills/shorty");
    let shorty_dir = shorty.join(".claude/skills");
    std::fs::create_dir_all(&shorty_dir).expect("create shorty link dir");
    std::fs::write(shorty_dir.join("shorty"), cased_text("shorty")).expect("write shorty stub");
    let has_short = shorty.join("CLAUDE~1/skills/shorty").is_file();
    let shorty_detail = details(&mut j, &shorty).await;
    let shorty_follows = if has_short {
        is_file(&shorty_dir.join("shorty"))
            && std::fs::read_to_string(shorty_dir.join("shorty")).ok() == Some(cased_text("shorty"))
            && shorty_detail.contains("marks CLAUDE~1/skills/shorty skip-worktree")
    } else {
        linked(&shorty_dir.join("shorty"))
    };
    j.guard(
        "a flagged entry indexed under a Windows short name keeps the stub where the volume resolves it",
        shorty_follows,
        json!({ "followsVolume": shorty_follows }),
    );

    let mut nonascii_ok = true;
    for (name, alias) in [("s", "\u{017f}"), ("k9", "\u{212a}9"), ("ss", "\u{00df}")] {
        let rel = format!(".claude/skills/{name}");
        let alias_rel = format!(".claude/skills/{alias}");
        let dir = tracked(
            name,
            &["claude"],
            &[
                ("120000", &rel, &cased_text(name)),
                ("120000", &alias_rel, &cased_text(name)),
            ],
        );
        skip_worktree(&dir, &alias_rel);
        let sdir = dir.join(".claude/skills");
        std::fs::create_dir_all(&sdir).expect("create non-ascii alias link dir");
        std::fs::write(sdir.join(name), cased_text(name)).expect("write non-ascii alias stub");
        let folds_alias = dir.join(&alias_rel).is_file();
        let detail = details(&mut j, &dir).await;
        let ok = if folds_alias {
            is_file(&sdir.join(name))
                && std::fs::read_to_string(sdir.join(name)).ok() == Some(cased_text(name))
                && detail.contains(&format!("marks {alias_rel} skip-worktree"))
        } else {
            linked(&sdir.join(name))
        };
        nonascii_ok = nonascii_ok && ok;
    }
    j.guard(
        "a flagged non-ASCII alias keeps the stub where the volume folds it",
        nonascii_ok,
        json!({ "followsVolume": nonascii_ok }),
    );

    j.step("committed skills checked out with core.autocrlf=true, Git for Windows' default");
    let origin = sandbox.fixture_repo("endings-origin", &[("README.md", "# app\n")]);
    sandbox.git(&origin, &["config", "core.autocrlf", "false"]);
    let kept = [
        "mixed",
        "edited",
        "committed",
        "binary",
        "script",
        "copied",
        "recopied",
    ];
    for name in kept {
        let store = origin.join(".agents/hyprlayer/skills").join(name);
        write_skill(&store, name);
        std::fs::write(store.join("run.bat"), "@echo off\r\necho hi\r\n").expect("a CRLF file");
        std::fs::write(store.join("data.bin"), b"\0one\ntwo\n").expect("a binary");
    }
    let copy = |checkout: &Path, name: &str| {
        let to = checkout.join(".claude/skills").join(name);
        copy_tree(&checkout.join(".agents/hyprlayer/skills").join(name), &to);
        hyprlayer_core::skill_sources::layout::mark_copy(&to).expect("mark the copy");
    };
    copy(&origin, "copied");
    write_project_lock(
        &origin,
        &kept.map(|name| match name {
            "copied" | "recopied" => (name, &["claude"][..]),
            _ => (name, &[][..]),
        }),
    );
    sandbox.git(&origin, &["add", "--all"]);
    sandbox.git(&origin, &["commit", "--quiet", "--message", "Skills"]);
    let checkout = origin.with_file_name("endings");
    let (from, to) = (origin.display().to_string(), checkout.display().to_string());
    sandbox.git(&origin, &["config", "--global", "core.autocrlf", "true"]);
    sandbox.git(&origin, &["clone", "--quiet", &from, &to]);
    [&origin, &checkout]
        .iter()
        .for_each(|dir| copy(dir, "recopied"));
    let store = checkout.join(".agents/hyprlayer/skills");
    let has_crlf = std::fs::read(store.join("mixed/SKILL.md"))
        .is_ok_and(|text| text.windows(2).any(|pair| pair == b"\r\n"));
    let states = async |j: &mut Journey, dir: &Path| -> BTreeMap<String, String> {
        j.call(
            &client,
            Request::ListSkillLocks {
                project_path: Some(dir.display().to_string()),
            },
        )
        .await
        .expect("list_skill_locks")
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| text(row, "/scope") == "project")
        .map(|row| (text(row, "/name"), text(row, "/state")))
        .collect()
    };
    let fresh = states(&mut j, &checkout).await;
    let report = j
        .call(
            &client,
            Request::RestoreSkills {
                project_path: Some(to.clone()),
                scope: SkillScope::Project,
            },
        )
        .await
        .expect("restore the checkout's skills");
    let outcomes: BTreeMap<String, String> = report
        .pointer("/entries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|entry| (text(entry, "/name"), text(entry, "/outcome")))
        .collect();
    let dirty = sandbox.git(&checkout, &["status", "--porcelain"]);
    let all_ok = |found: &BTreeMap<String, String>| {
        kept.len() == found.len() && found.values().all(|state| state == "ok")
    };
    j.guard(
        "they read as installed, copies of them included, and Restore changes nothing",
        has_crlf
            && all_ok(&fresh)
            && all_ok(&outcomes)
            && dirty.trim() == "?? .claude/skills/recopied/",
        json!({ "crlf": has_crlf, "states": fresh, "restore": outcomes, "gitStatus": dirty.trim() }),
    );

    let replace = |rel: &str, from: &[u8], to: &[u8]| {
        let file = store.join(rel);
        let bytes = std::fs::read(&file).expect("read a skill file");
        let at = bytes
            .windows(from.len())
            .position(|window| window == from)
            .expect("the bytes to replace");
        let edited = [&bytes[..at], to, &bytes[at + from.len()..]].concat();
        std::fs::write(&file, edited).expect("edit a skill file");
    };
    replace("edited/SKILL.md", b"Body.", b"Changed.");
    replace("committed/SKILL.md", b"Body.", b"Changed.");
    sandbox.git(
        &checkout,
        &[
            "commit",
            "--quiet",
            "--message",
            "Edit",
            "--",
            ".agents/hyprlayer/skills/committed",
        ],
    );
    replace("binary/data.bin", b"one\ntwo\n", b"one\r\ntwo\r\n");
    replace("script/run.bat", b"off\r\n", b"off\n");
    let after = states(&mut j, &checkout).await;
    let converted = origin.join(".agents/hyprlayer/skills/mixed/SKILL.md");
    let lf = std::fs::read_to_string(&converted).expect("read an LF file");
    std::fs::write(&converted, lf.replace('\n', "\r\n")).expect("convert it by hand");
    let by_hand = states(&mut j, &origin).await;
    j.guard(
        "an edit, committed or not, a binary's changed line ending, a CRLF file turned to LF, and a conversion git didn't make each still read as missing",
        ["edited", "committed", "binary", "script"]
            .iter()
            .all(|name| after.get(*name).is_some_and(|state| state == "missing"))
            && after.values().filter(|state| *state == "ok").count() == 3
            && by_hand.values().filter(|state| *state != "ok").count() == 1
            && by_hand["mixed"] == "missing",
        json!({ "checkout": after, "convertedByHand": by_hand }),
    );

    let removed = j
        .call(
            &client,
            Request::RemoveSkill {
                project_path: Some(to),
                scope: SkillScope::Project,
                name: "copied".into(),
            },
        )
        .await;
    let left =
        [checkout.join(".claude/skills/copied"), store.join("copied")].map(|dir| dir.exists());
    j.guard(
        "Remove takes a committed copy git checked out with CRLF",
        removed.is_ok() && left == [false, false],
        json!({ "removed": removed.err().map(|e| e.code), "left": left }),
    );

    j.step("shutdown");
    let stopped = server.shutdown(&client).await;
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code(), "listening": stopped.still_listening }),
    );

    j.finish();
}

/// `~/code/skill-src`: the GitHub repo `code/skill-src` as `HYPRLAYER_SKILLS_GIT_BASE` sees it.
fn skill_source(sandbox: &Sandbox) -> std::path::PathBuf {
    let skill = |name: &str| {
        format!("---\nname: {name}\ndescription: Source skill {name}.\n---\n\nBody.\n")
    };
    let demo = "---\nname: demo\ndescription: Demo skill.\nallowed-tools: Bash(git:*), Read\n---\n\nDemo body.\n";
    let src = sandbox.fixture_repo(
        "skill-src",
        &[
            ("README.md", "# skill-src\n"),
            ("skills/demo/SKILL.md", demo),
            ("skills/demo/scripts/run.sh", "#!/bin/sh\necho demo\n"),
            ("skills/demo/refs/notes.md", "notes\n"),
            ("skills/other/SKILL.md", &skill("other")),
            ("skills/commit/SKILL.md", &skill("commit")),
            ("skills/bad/SKILL.md", &skill("Bad Name")),
            ("skills/tools-v2/SKILL.md", &skill("tools")),
        ],
    );
    sandbox.git(&src, &["add", "--all"]);
    sandbox.git(
        &src,
        &["update-index", "--chmod=+x", "skills/demo/scripts/run.sh"],
    );
    // WHY: the link goes into the index as git stores one, so the commit is the same where a checkout can't hold a link.
    let link_target = sandbox.root.join("readme-link-target");
    std::fs::write(&link_target, "../../README.md").expect("write the link's target");
    let blob = sandbox.git(
        &src,
        &["hash-object", "-w", &link_target.display().to_string()],
    );
    sandbox.git(
        &src,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{blob},skills/demo/link"),
        ],
    );
    sandbox.git(
        &src,
        &[
            "commit",
            "--quiet",
            "--message",
            "Mark the script executable",
        ],
    );
    sandbox.git(&src, &["reset", "--quiet", "--hard"]);
    sandbox.git(&src, &["config", "uploadpack.allowFilter", "true"]);
    sandbox.git(&src, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
    sandbox.git(&src, &["tag", "v1"]);
    sandbox.git(&src, &["branch", "release/v2"]);
    src
}

/// Answers `/api/skills/...` with a leaderboard page, anything else with a search body, and logs each request line.
async fn skills_sh_stub() -> (std::net::SocketAddr, Arc<Mutex<Vec<String>>>, Arc<AtomicU8>) {
    const BOARD: &str = r#"{"skills":[{"source":"code/skill-src","skillId":"demo","name":"demo","installs":3700000,"weeklyInstalls":[1,2],"isOfficial":true},{"source":"code/skill-src","skillId":"other","name":"other","installs":1200,"isOfficial":false},{"source":"uizze.sh","skillId":"ui","name":"ui","installs":9}],"total":3,"hasMore":true,"page":1}"#;
    const BODY: &str = r#"{"skills":[{"id":"code/skill-src/demo","source":"code/skill-src","skillId":"demo","name":"demo","installs":42},{"id":"code/skill-src/tools","source":"code/skill-src","skillId":"tools","name":"tools","installs":1},{"id":"x","source":"not-a-repo","skillId":"y","name":"y","installs":0}]}"#;
    const OWNER_BODY: &str = r#"{"skills":[{"id":"code/skill-src/demo","source":"code/skill-src","skillId":"demo","name":"demo","installs":42},{"id":"code/skill-src/tools","source":"code/skill-src","skillId":"tools","name":"tools","installs":1},{"id":"other/repo/leak","source":"other/repo","skillId":"leak","name":"leak","installs":99},{"id":"x","source":"not-a-repo","skillId":"y","name":"y","installs":0}]}"#;
    const TOPIC_REACT: &str = concat!(
        "<!doctype html><html><head>",
        "<link rel=\"preload\" href=\"/linked/repo/skill\">",
        "<style>a::after{content:\"<a href='/styled/repo/skill'>\"}</style>",
        "<script>self.__next_f.push([1,\"<a href=\\\"/scripted/repo/skill\\\">\"])</script>",
        "</head><body>",
        "<!-- <a href=\"/commented/repo/skill\">comment</a> -->",
        "<nav><a href=\"/topic/nextjs\">Next.js</a><a href=\"/_next/static/chunk\">chunk</a></nav>",
        "<a href=\"https://evil.com/ext/repo/skill\">ext</a>",
        "<a href=\"//evil.com/proto/repo/skill\">proto</a>",
        "<a href=\"/../etc/passwd\">dotdot</a>",
        "<a href=\"/owner/../skill\">dotdot2</a>",
        "<a href=\"/owner/repo/..\">dotdot3</a>",
        "<a href=\"/owner/repo/skill?q=1\">query</a>",
        "<a href=\"/owner/repo/skill#frag\">frag</a>",
        "<a href=\"/owner/repo/skill/extra\">four</a>",
        "<a href=\"/-bad/repo/skill\">dash</a>",
        "<a href=\"/bad--owner/repo/skill\">ddash</a>",
        "<a class=\"row\" href=\"/vercel-labs/agent-skills/vercel-react-best-practices\">react</a>",
        "<a href='/shadcn/ui/shadcn'>shadcn</a>",
        "<a href=\"/vercel-labs/agent-skills/vercel-react-best-practices\">dup</a>",
        "<a data-href=\"/evil/repo/fake\" href=\"/anthropics/skills/webapp-testing\">test</a>",
        "</body></html>"
    );
    const TOPIC_EMPTY: &str = "<!doctype html><html><body>HOSTILE-TOPIC-PAGE-BODY<a href=\"/topic/react\">back</a></body></html>";
    let official_ok = {
        let payload = concat!(
            r#"{"owners":["#,
            r#"{"owner":"anthropics","repos":[{"repo":"anthropics/skills","totalInstalls":200,"skills":[{"name":"pdf","installs":100},{"name":"pdf","installs":3},{"name":"../evil","installs":5}]}]},"#,
            r#"{"owner":"stripe","repos":[{"repo":"stripe/ai","totalInstalls":500,"skills":[{"name":"stripe-best-practices","installs":500}]}]},"#,
            r#"{"owner":"bad--owner","repos":[{"repo":"bad--owner/repo","totalInstalls":9,"skills":[{"name":"ignored","installs":9}]}]},"#,
            r#"{"owner":"vercel-labs","repos":[{"repo":"other/repo","totalInstalls":8,"skills":[{"name":"mismatch","installs":8}]}]}"#,
            r#"],"totalOwners":4,"totalRepos":4,"totalSkills":6,"generatedAt":"2026-05-28T00:00:00Z"}"#
        );
        let full = format!(r#"2e:["$","$L38",null,{{"data":{payload}}}]"#);
        let split = full.len() / 2;
        let c1 = serde_json::to_string(&full[..split]).expect("encode chunk 1");
        let c2 = serde_json::to_string(&full[split..]).expect("encode chunk 2");
        format!(
            "<!doctype html><html><body><script>self.__next_f.push([1,{c1}])</script><script>self.__next_f.push([1,{c2}])</script></body></html>"
        )
    };
    let official_truncated = {
        let chunk = serde_json::to_string(
            r#"2e:["$","$L38",null,{"data":{"owners":[{"owner":"stripe","repos":[{"repo":"stripe/ai","totalInstalls":500,"skills":[{"name":"stripe-best-practices","installs":500}]}]}],"totalOwners":1,"totalRepos":1,"totalSkills":6996}}]"#,
        )
        .expect("encode truncated chunk");
        format!(
            "<!doctype html><html><body>HOSTILE-OFFICIAL-BODY<script>self.__next_f.push([1,{chunk}])</script></body></html>"
        )
    };
    const OFFICIAL_CHANGED: &str =
        "<!doctype html><html><body>HOSTILE-CHANGED-OFFICIAL<div>new layout</div></body></html>";
    let official_ok = Arc::new(official_ok);
    let official_truncated = Arc::new(official_truncated);
    let official_mode = Arc::new(AtomicU8::new(0));
    let topic_huge: String = {
        let mut html = String::from("<!doctype html><html><body>");
        for i in 0..510 {
            html.push_str(&format!("<a href=\"/owner/repo/skill-{i:03}\">s{i}</a>"));
        }
        html.push_str("</body></html>");
        html
    };
    let topic_huge = Arc::new(topic_huge);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the stub");
    let addr = listener.local_addr().expect("stub address");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let log = requests.clone();
    let mode_ref = official_mode.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let log = log.clone();
            let topic_huge = topic_huge.clone();
            let official_ok = official_ok.clone();
            let official_truncated = official_truncated.clone();
            let mode_ref = mode_ref.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let line = String::from_utf8_lossy(&head);
                let first = line.lines().next().unwrap_or_default().to_string();
                log.lock().expect("request log").push(first.clone());
                if first.starts_with("GET /official ") {
                    let response = "HTTP/1.1 308 Permanent Redirect\r\nLocation: /official-resolved\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(response.as_bytes()).await;
                    return;
                }
                let (status, content_type, body): (&str, &str, &str) =
                    if first.starts_with("GET /official-resolved ") {
                        match mode_ref.load(Ordering::SeqCst) {
                            0 => ("200 OK", "text/html; charset=utf-8", official_ok.as_str()),
                            1 => (
                                "200 OK",
                                "text/html; charset=utf-8",
                                official_truncated.as_str(),
                            ),
                            2 => ("200 OK", "text/html; charset=utf-8", OFFICIAL_CHANGED),
                            _ => ("429 Too Many Requests", "text/plain", "rate limited"),
                        }
                    } else if first.starts_with("GET /api/skills/all-time/") {
                        ("200 OK", "application/json", BOARD)
                    } else if first.starts_with("GET /api/skills/") {
                        (
                            "400 Bad Request",
                            "application/json",
                            r#"{"error":"Invalid view"}"#,
                        )
                    } else if first.starts_with("GET /topic/react") {
                        ("200 OK", "text/html; charset=utf-8", TOPIC_REACT)
                    } else if first.starts_with("GET /topic/design") {
                        ("200 OK", "text/html; charset=utf-8", topic_huge.as_str())
                    } else if first.starts_with("GET /topic/marketing") {
                        ("200 OK", "text/html; charset=utf-8", TOPIC_EMPTY)
                    } else if first.starts_with("GET /topic/") {
                        ("502 Bad Gateway", "text/html", "bad gateway")
                    } else if first.starts_with("GET /api/search?q=refuse") {
                        (
                            "503 Service Unavailable",
                            "application/json",
                            r#"{"error":"Unavailable"}"#,
                        )
                    } else if first.starts_with("GET /api/search?") && first.contains("&owner=") {
                        ("200 OK", "application/json", OWNER_BODY)
                    } else {
                        ("200 OK", "application/json", BODY)
                    };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    (addr, requests, official_mode)
}

fn skills_sh_request(project: &str, source: &str, skill_id: &str) -> Request {
    Request::PreviewSkillInstall {
        project_path: Some(project.to_string()),
        source: SkillSourceInput::SkillsSh {
            source: source.to_string(),
            skill_id: skill_id.to_string(),
        },
    }
}

#[allow(clippy::too_many_arguments)]
async fn check_skills_sh_step(
    j: &mut Journey,
    client: &RpcClient,
    sandbox: &Sandbox,
    project: &str,
    demo_hash: &str,
    global_lock: &Path,
    skill_store: &Path,
    api_requests: &Arc<Mutex<Vec<String>>>,
    official_mode: &Arc<AtomicU8>,
) {
    j.step("skills.sh");
    let searched = j
        .call(
            client,
            Request::SearchSkillSource {
                query: "demo tools".into(),
            },
        )
        .await
        .expect("search skills.sh");
    let requests_after_search = api_requests.lock().expect("request log").clone();
    j.guard(
        "search maps results",
        searched
            == json!([
                { "name": "demo", "source": "code/skill-src", "skillId": "demo", "installs": 42.0 },
                { "name": "tools", "source": "code/skill-src", "skillId": "tools", "installs": 1.0 },
            ])
            && requests_after_search == ["GET /api/search?q=demo+tools&limit=20 HTTP/1.1"],
        json!({ "results": searched, "requests": requests_after_search }),
    );
    let short = j
        .call(
            client,
            Request::SearchSkillSource {
                query: " d ".into(),
            },
        )
        .await
        .expect("search with a short query");
    let requests_after_short = api_requests.lock().expect("request log").len();
    j.guard(
        "a short query never calls out",
        short == json!([]) && requests_after_short == requests_after_search.len(),
        json!({ "results": short, "requests": requests_after_short }),
    );
    let board = j
        .call(
            client,
            Request::SkillLeaderboard {
                view: SkillsShView::AllTime,
                page: 1,
            },
        )
        .await
        .expect("load a leaderboard page");
    let board_request = api_requests
        .lock()
        .expect("request log")
        .last()
        .cloned()
        .unwrap_or_default();
    j.guard(
        "a leaderboard page maps rows and paging",
        board
            == json!({
                "skills": [
                    { "name": "demo", "source": "code/skill-src", "skillId": "demo", "installs": 3700000.0, "isOfficial": true },
                    { "name": "other", "source": "code/skill-src", "skillId": "other", "installs": 1200.0 },
                ],
                "hasMore": true,
            })
            && board_request == "GET /api/skills/all-time/1 HTTP/1.1",
        json!({ "page": board, "request": board_request }),
    );
    Box::pin(check_skills_sh_refusal(
        j,
        client,
        api_requests,
        official_mode,
    ))
    .await;

    let picked = j
        .call(client, skills_sh_request(project, "code/skill-src", "demo"))
        .await
        .expect("preview a skills.sh pick");
    j.alias(text(&picked, "/token"), "$TOKEN_SH_DEMO");
    let traversal = j
        .call(client, skills_sh_request(project, "../etc", "demo"))
        .await
        .err()
        .map(|e| e.code);
    j.guard(
        "a pick previews the folder it names",
        text(&picked, "/path") == "skills/demo"
            && text(&picked, "/hash") == demo_hash
            && text(&picked, "/source") == "skills.sh"
            && traversal.as_deref() == Some("skill_source_invalid"),
        json!({
            "path": text(&picked, "/path"),
            "same_hash": text(&picked, "/hash") == demo_hash,
            "source": text(&picked, "/source"),
            "traversal": traversal,
        }),
    );

    let tools = j
        .call(
            client,
            skills_sh_request(project, "code/skill-src", "tools"),
        )
        .await
        .expect("preview a frontmatter-named pick");
    j.alias(text(&tools, "/token"), "$TOKEN_SH_TOOLS");
    let tools_install = install_with(
        client,
        project,
        &text(&tools, "/token"),
        SkillScope::Global,
        &BOTH,
    )
    .await;
    let tools_entry = sandbox
        .read_json(global_lock)
        .pointer("/skills/tools")
        .cloned();
    let tools_stored = skill_store.join("tools/SKILL.md").is_file();
    j.guard(
        "a frontmatter name resolves",
        text(&tools, "/path") == "skills/tools-v2"
            && text(&tools, "/name") == "tools"
            && tools_install.is_ok()
            && tools_stored
            && tools_entry
                .as_ref()
                .is_some_and(|e| text(e, "/source") == "skills.sh"),
        json!({
            "path": text(&tools, "/path"),
            "name": text(&tools, "/name"),
            "install_ok": tools_install.is_ok(),
            "store_folder_tools": tools_stored,
            "lock_source": tools_entry.as_ref().map(|e| text(e, "/source")),
        }),
    );
    j.call(
        client,
        Request::RemoveSkill {
            project_path: None,
            scope: SkillScope::Global,
            name: "tools".into(),
        },
    )
    .await
    .expect("remove tools");

    let solo = sandbox.fixture_repo(
        "solo",
        &[(
            "SKILL.md",
            "---\nname: solo\ndescription: A repo that is one skill.\n---\n\nSolo body.\n",
        )],
    );
    sandbox.git(&solo, &["config", "uploadpack.allowFilter", "true"]);
    let root_pick = j
        .call(client, skills_sh_request(project, "code/solo", "solo"))
        .await;
    if let Ok(got) = &root_pick {
        j.alias(text(got, "/token"), "$TOKEN_SH_SOLO");
    }
    j.guard(
        "a pick whose skill is the repo root falls back to the root SKILL.md",
        root_pick
            .as_ref()
            .is_ok_and(|got| text(got, "/path").is_empty() && text(got, "/name") == "solo"),
        json!({
            "path": root_pick.as_ref().ok().map(|got| text(got, "/path")),
            "name": root_pick.as_ref().ok().map(|got| text(got, "/name")),
            "error": root_pick.as_ref().err().map(|e| e.code.clone()),
        }),
    );

    let spaced = sandbox.fixture_repo(
        "official-src",
        &[(
            "skills/agent-development/SKILL.md",
            "---\nname: agent-development\ndescription: Spaced official name.\n---\n\nBody.\n",
        )],
    );
    sandbox.git(&spaced, &["config", "uploadpack.allowFilter", "true"]);
    let spaced_pick = j
        .call(
            client,
            skills_sh_request(project, "code/official-src", "agent development"),
        )
        .await;
    if let Ok(got) = &spaced_pick {
        j.alias(text(got, "/token"), "$TOKEN_SH_SPACED");
    }
    j.guard(
        "an official name with spaces resolves its hyphenated skill folder",
        spaced_pick.as_ref().is_ok_and(|got| {
            text(got, "/path") == "skills/agent-development"
                && text(got, "/name") == "agent-development"
        }),
        json!({
            "path": spaced_pick.as_ref().ok().map(|got| text(got, "/path")),
            "name": spaced_pick.as_ref().ok().map(|got| text(got, "/name")),
            "error": spaced_pick.as_ref().err().map(|e| e.code.clone()),
        }),
    );

    let unknown = j
        .call(client, skills_sh_request(project, "code/skill-src", "nope"))
        .await
        .err()
        .map(|e| e.code);
    j.guard(
        "an unknown id is refused",
        unknown.as_deref() == Some("skill_not_found_in_source"),
        json!({ "code": unknown }),
    );
}

async fn check_skills_sh_filters(
    j: &mut Journey,
    client: &RpcClient,
    api_requests: &Arc<Mutex<Vec<String>>>,
    official_mode: &Arc<AtomicU8>,
) {
    official_mode.store(0, Ordering::SeqCst);
    let official_before = api_requests.lock().expect("request log").len();
    let official_rows = j
        .call(client, Request::SkillOfficialList {})
        .await
        .expect("load official skills page");
    let official_reqs: Vec<String> = api_requests
        .lock()
        .expect("request log")
        .iter()
        .skip(official_before)
        .cloned()
        .collect();
    official_mode.store(1, Ordering::SeqCst);
    let official_truncated = j
        .call(client, Request::SkillOfficialList {})
        .await
        .expect_err("truncated official payload is rejected");
    official_mode.store(2, Ordering::SeqCst);
    let official_changed = j
        .call(client, Request::SkillOfficialList {})
        .await
        .expect_err("changed official page shape is rejected");
    official_mode.store(3, Ordering::SeqCst);
    let official_refused = j
        .call(client, Request::SkillOfficialList {})
        .await
        .expect_err("HTTP 429 on official page surfaces refusal");
    official_mode.store(0, Ordering::SeqCst);
    j.guard(
        "official page follows 308 redirect, sorts valid unique rows by installs, drops invalid rows, and refuses truncated or changed pages",
        official_rows
            == json!([
                { "name": "stripe-best-practices", "source": "stripe/ai", "skillId": "stripe-best-practices", "installs": 500.0, "isOfficial": true },
                { "name": "pdf", "source": "anthropics/skills", "skillId": "pdf", "installs": 100.0, "isOfficial": true },
            ])
            && official_reqs
                == [
                    "GET /official HTTP/1.1",
                    "GET /official-resolved HTTP/1.1",
                ]
            && official_truncated.code == "skill_source_unreadable"
            && official_truncated.remedy.is_none()
            && !official_truncated.message.contains("HOSTILE-OFFICIAL-BODY")
            && official_changed.code == "skill_source_unreadable"
            && official_changed.remedy.is_none()
            && !official_changed.message.contains("HOSTILE-CHANGED-OFFICIAL")
            && official_refused.code == "skill_source_refused"
            && official_refused.message == "The skill source refused the request (HTTP 429)."
            && official_refused.remedy.is_none(),
        json!({
            "rows": official_rows,
            "requests": official_reqs,
            "truncated": { "code": official_truncated.code, "message": official_truncated.message, "remedy": official_truncated.remedy },
            "changed": { "code": official_changed.code, "message": official_changed.message, "remedy": official_changed.remedy },
            "refused": { "code": official_refused.code, "message": official_refused.message, "remedy": official_refused.remedy },
        }),
    );

    let topic_rows = j
        .call(
            client,
            Request::SkillTopicList {
                topic: SkillsShTopic::React,
            },
        )
        .await
        .expect("load a topic page");
    let topic_request = api_requests
        .lock()
        .expect("request log")
        .last()
        .cloned()
        .unwrap_or_default();
    let empty_topic = j
        .call(
            client,
            Request::SkillTopicList {
                topic: SkillsShTopic::Marketing,
            },
        )
        .await
        .expect_err("a topic page with no skill links errors");
    let refused_topic = j
        .call(
            client,
            Request::SkillTopicList {
                topic: SkillsShTopic::Testing,
            },
        )
        .await
        .expect_err("a refused topic page surfaces HTTP status");
    let capped_topic = j
        .call(
            client,
            Request::SkillTopicList {
                topic: SkillsShTopic::Design,
            },
        )
        .await
        .expect("a large topic page caps at 500 rows");
    let capped_len = capped_topic.as_array().map_or(0, Vec::len);
    j.guard(
        "a topic page extracts only valid unique skill links in page order and never leaks page text",
        topic_rows
            == json!([
                { "name": "vercel-react-best-practices", "source": "vercel-labs/agent-skills", "skillId": "vercel-react-best-practices", "installs": null },
                { "name": "shadcn", "source": "shadcn/ui", "skillId": "shadcn", "installs": null },
                { "name": "webapp-testing", "source": "anthropics/skills", "skillId": "webapp-testing", "installs": null },
            ])
            && topic_request == "GET /topic/react HTTP/1.1"
            && empty_topic.code == "skill_source_unreadable"
            && empty_topic.remedy.is_none()
            && !empty_topic.message.contains("HOSTILE-TOPIC-PAGE")
            && refused_topic.code == "skill_source_refused"
            && refused_topic.remedy.is_none()
            && capped_len == 500,
        json!({
            "rows": topic_rows,
            "request": topic_request,
            "cappedLen": capped_len,
            "emptyTopic": { "code": empty_topic.code, "message": empty_topic.message, "remedy": empty_topic.remedy },
            "refusedTopic": { "code": refused_topic.code, "message": refused_topic.message, "remedy": refused_topic.remedy },
        }),
    );

    let owner_all = j
        .call(
            client,
            Request::SkillOwnerSearch {
                owner: "code".into(),
                query: String::new(),
            },
        )
        .await
        .expect("list skills by owner");
    let owner_all_request = api_requests
        .lock()
        .expect("request log")
        .last()
        .cloned()
        .unwrap_or_default();
    let owner_filtered = j
        .call(
            client,
            Request::SkillOwnerSearch {
                owner: "code".into(),
                query: "demo & tools".into(),
            },
        )
        .await
        .expect("search within owner");
    let owner_filtered_request = api_requests
        .lock()
        .expect("request log")
        .last()
        .cloned()
        .unwrap_or_default();
    let requests_before_bad_owner = api_requests.lock().expect("request log").len();
    let mut bad_owner_codes = Vec::new();
    for bad in [
        "bad/owner",
        "-bad",
        "bad-",
        "a--b",
        "a b",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ] {
        let err = j
            .call(
                client,
                Request::SkillOwnerSearch {
                    owner: bad.into(),
                    query: String::new(),
                },
            )
            .await
            .expect_err("invalid GitHub owner is refused");
        bad_owner_codes.push(err.code);
    }
    let requests_after_bad_owner = api_requests.lock().expect("request log").len();
    j.guard(
        "owner search defaults empty query to owner, encodes parameters, drops other owners, and rejects invalid owners",
        owner_all
            == json!([
                { "name": "demo", "source": "code/skill-src", "skillId": "demo", "installs": 42.0 },
                { "name": "tools", "source": "code/skill-src", "skillId": "tools", "installs": 1.0 },
            ])
            && owner_all_request == "GET /api/search?q=code&owner=code&limit=200 HTTP/1.1"
            && owner_filtered
                == json!([
                    { "name": "demo", "source": "code/skill-src", "skillId": "demo", "installs": 42.0 },
                    { "name": "tools", "source": "code/skill-src", "skillId": "tools", "installs": 1.0 },
                ])
            && owner_filtered_request
                == "GET /api/search?q=demo+%26+tools&owner=code&limit=200 HTTP/1.1"
            && bad_owner_codes.iter().all(|c| c == "skill_owner_invalid")
            && requests_after_bad_owner == requests_before_bad_owner,
        json!({
            "ownerAll": owner_all,
            "ownerAllRequest": owner_all_request,
            "ownerFilteredRequest": owner_filtered_request,
            "badOwnerCodes": bad_owner_codes,
            "extraRequests": requests_after_bad_owner - requests_before_bad_owner,
        }),
    );
}

async fn check_skills_sh_refusal(
    j: &mut Journey,
    client: &RpcClient,
    api_requests: &Arc<Mutex<Vec<String>>>,
    official_mode: &Arc<AtomicU8>,
) {
    Box::pin(check_skills_sh_filters(
        j,
        client,
        api_requests,
        official_mode,
    ))
    .await;
    let refused_trending = j
        .call(
            client,
            Request::SkillLeaderboard {
                view: SkillsShView::Trending,
                page: 0,
            },
        )
        .await
        .expect_err("trending is refused by skills.sh");
    let refused_hot = j
        .call(
            client,
            Request::SkillLeaderboard {
                view: SkillsShView::Hot,
                page: 0,
            },
        )
        .await
        .expect_err("hot is refused by skills.sh");
    let refused_search = j
        .call(
            client,
            Request::SearchSkillSource {
                query: "refuse".into(),
            },
        )
        .await
        .expect_err("refused search surfaces HTTP status");
    j.guard(
        "a skill source HTTP refusal states the refusal plainly with no connection remedy",
        refused_trending.code == "skill_source_refused"
            && refused_trending.message == "The skill source refused the request (HTTP 400)."
            && refused_trending.remedy.is_none()
            && refused_hot.code == "skill_source_refused"
            && refused_hot.message == "The skill source refused the request (HTTP 400)."
            && refused_hot.remedy.is_none()
            && refused_search.code == "skill_source_refused"
            && refused_search.message == "The skill source refused the request (HTTP 503)."
            && refused_search.remedy.is_none(),
        json!({
            "trending": { "code": refused_trending.code, "message": refused_trending.message, "remedy": refused_trending.remedy },
            "hot": { "code": refused_hot.code, "message": refused_hot.message, "remedy": refused_hot.remedy },
            "search": { "code": refused_search.code, "message": refused_search.message, "remedy": refused_search.remedy },
        }),
    );
}

/// A `clash` branch carrying a skill for each name, then back to `main`.
fn commit_on_branch(sandbox: &Sandbox, src: &Path, branch: &str, names: &[&str]) {
    sandbox.git(src, &["checkout", "--quiet", "-b", branch]);
    for name in names {
        write_skill(&src.join("skills").join(name), name);
    }
    sandbox.git(src, &["add", "--all"]);
    sandbox.git(
        src,
        &["commit", "--quiet", "--message", "Add clashing skills"],
    );
    sandbox.git(src, &["checkout", "--quiet", "main"]);
}

fn preview_request(project: &str, url: &str) -> Request {
    Request::PreviewSkillInstall {
        project_path: Some(project.to_string()),
        source: SkillSourceInput::Url {
            url: url.to_string(),
        },
    }
}

/// Previews `<LINK_BASE>/<tail>`.
async fn preview(
    j: &mut Journey,
    client: &RpcClient,
    project: &str,
    tail: &str,
) -> Result<Value, WireError> {
    j.call(
        client,
        preview_request(project, &format!("{LINK_BASE}/{tail}")),
    )
    .await
}

fn install_request(
    project: &str,
    token: &str,
    scope: SkillScope,
    targets: &[SkillTarget],
) -> Request {
    Request::InstallSkill {
        project_path: Some(project.to_string()),
        token: token.to_string(),
        scope,
        targets: targets.to_vec(),
    }
}

/// Unrecorded: refusals and races don't need a transcript line each.
async fn install_with(
    client: &RpcClient,
    project: &str,
    token: &str,
    scope: SkillScope,
    targets: &[SkillTarget],
) -> Result<Value, WireError> {
    client
        .call(install_request(project, token, scope, targets))
        .await
        .map(|response| serde_json::to_value(&response).unwrap_or(Value::Null))
}

fn lock_field(sandbox: &Sandbox, lock: &Path, folder: &str, field: &str) -> String {
    text(
        &sandbox.read_json(lock),
        &format!("/skills/{folder}/{field}"),
    )
}

fn lock_skills(sandbox: &Sandbox, lock: &Path) -> Vec<String> {
    sandbox
        .read_json(lock)
        .pointer("/skills")
        .and_then(Value::as_object)
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create a copy dir");
    for entry in std::fs::read_dir(from)
        .expect("read a dir to copy")
        .flatten()
    {
        let dest = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).expect("copy a file");
        }
    }
}

fn write_skill(dir: &Path, name: &str) {
    std::fs::create_dir_all(dir).expect("create a skill dir");
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: Probe skill {name}.\n---\n\nBody.\n"),
    )
    .expect("write a SKILL.md");
}

fn rows_named<'a>(rows: &'a Value, name: &str) -> Vec<&'a Value> {
    rows.as_array()
        .map(|all| all.iter().filter(|r| text(r, "/name") == name).collect())
        .unwrap_or_default()
}

fn strings(row: &Value, pointer: &str) -> Vec<String> {
    row.pointer(pointer)
        .and_then(Value::as_array)
        .map(|items| items.iter().map(|i| text(i, "")).collect())
        .unwrap_or_default()
}

fn write_project_lock(checkout: &Path, entries: &[(&str, &[&str])]) {
    let store = checkout.join(".agents/hyprlayer/skills");
    let skills: serde_json::Map<String, Value> = entries
        .iter()
        .map(|(folder, targets)| {
            let hash = hyprlayer_core::skill_sources::content_hash(&store.join(folder))
                .expect("hash the store");
            let entry = json!({
                "commit": "0000000000000000000000000000000000000000",
                "hash": hash,
                "path": "skills/other",
                "ref": "main",
                "repo": "code/skill-src",
                "source": "github",
                "targets": targets,
            });
            (folder.to_string(), entry)
        })
        .collect();
    std::fs::write(
        checkout.join(".agents/hyprlayer/skills.lock"),
        serde_json::to_string_pretty(&json!({ "skills": skills, "version": 1 })).expect("lock"),
    )
    .expect("write the lock");
}
