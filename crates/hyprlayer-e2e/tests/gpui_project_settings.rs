//! The GPUI Project settings dialog (`ProjectSettingsDialog`) against the real server, driven by
//! clicks and typing: worktree files, repo branch types, scripts (autosave and the flush on
//! close), backend health, and the failures that keep it honest. Needs `--features gpui`.

use std::path::Path;
use std::time::{Duration, Instant};

use gpui::Focusable as _;
use hyprlayer_core::branch_prefix::BranchPrefix;
use hyprlayer_core::repo_settings::ScriptSettings;
use hyprlayer_core::settings::LeadRuleScope;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{mac, painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);
const SETUP_SH: &str = "pwd > \"$HOME/e2e-setup-ran\"";
const ARCHIVE_SH: &str = "pwd > \"$HOME/e2e-archive-ran\"";
#[cfg(unix)]
const SETUP: &str = SETUP_SH;
#[cfg(unix)]
const ARCHIVE: &str = ARCHIVE_SH;
#[cfg(windows)]
const SETUP: &str = "pwd > \"$env:USERPROFILE/e2e-setup-ran\"";
#[cfg(windows)]
const ARCHIVE: &str = "pwd > \"$env:USERPROFILE/e2e-archive-ran\"";
const RUN_LINES: [&str; 4] = ["npm ci", "npm test", "npm run lint", "npm run build"];

fn ps(d: &Value) -> &Value {
    &d["shell"]["projectSettings"]
}

fn ready(d: &Value, section: &str) -> bool {
    ps(d)[section]["state"] == json!("ready")
}

fn select_all() -> &'static str {
    if mac() {
        "cmd-a"
    } else {
        "ctrl-a"
    }
}

/// Clicks a field and replaces its text, as a user selecting all and typing would.
fn fill(shell: &mut Shell, id: &str, text: &str) -> bool {
    let clicked = shell.click(id);
    shell.key(select_all());
    shell.type_text(text);
    clicked
}

/// The section list's entries, each with the section the body shows for it.
const PAGES: [(&str, &str); 5] = [
    ("scripts", "psettings-scripts"),
    ("lead", "psettings-lead"),
    ("files", "psettings-files"),
    ("branches", "psettings-branch-types"),
    ("health", "psettings-health"),
];

fn page_section(page: &str) -> &'static str {
    PAGES
        .iter()
        .find(|(id, _)| *id == page)
        .map(|(_, section)| *section)
        .expect("a section list entry")
}

/// Clicks `page` in the section list and waits until the body shows that section.
fn show(shell: &mut Shell, page: &str) -> bool {
    let clicked = shell.click(&format!("psettings-nav:{page}"));
    let section = page_section(page);
    let (shown, _) = shell.wait(SETTLE, |d| {
        ps(d)["section"] == json!(page) && painted(d, section)
    });
    clicked && shown
}

/// The sections the body paints, in list order.
fn painted_sections(d: &Value) -> Vec<&'static str> {
    PAGES
        .iter()
        .filter(|(_, section)| painted(d, section))
        .map(|(id, _)| *id)
        .collect()
}

/// The section list's painted entries, top to bottom.
fn nav_order(shell: &mut Shell) -> Vec<&'static str> {
    let mut placed: Vec<(f32, &'static str)> = PAGES
        .iter()
        .filter_map(|(id, _)| {
            let top = shell.bounds_of(&format!("psettings-nav:{id}"))?.origin.y;
            Some((f32::from(top), *id))
        })
        .collect();
    placed.sort_by(|a, b| a.0.total_cmp(&b.0));
    placed.into_iter().map(|(_, id)| id).collect()
}

fn open(shell: &mut Shell, path: &str) {
    let path = path.to_string();
    shell.nav(move |n, window, cx| n.project_settings(&path, window, cx));
}

/// Escape, then a frame per poll until the exit transition ends: test mode draws none unasked.
fn close(shell: &mut Shell) -> bool {
    shell.key("escape");
    let deadline = Instant::now() + SETTLE;
    loop {
        shell.ask(json!({ "op": "state" }));
        let (gone, _) = shell.wait(Duration::from_millis(100), |d| ps(d).is_null());
        if gone || Instant::now() > deadline {
            return gone;
        }
    }
}

fn files(io: &Io, client: &RpcClient, path: &str) -> Vec<String> {
    io.handle()
        .block_on(client.get_worktree_files(path.to_string()))
        .unwrap_or_default()
}

fn repo_types(io: &Io, client: &RpcClient, path: &str) -> Vec<BranchPrefix> {
    io.handle()
        .block_on(client.get_branch_prefixes(path.to_string()))
        .map(|p| p.repo)
        .unwrap_or_default()
}

fn scripts(io: &Io, client: &RpcClient, path: &str) -> ScriptSettings {
    io.handle()
        .block_on(client.get_scripts(path.to_string()))
        .unwrap_or_default()
}

fn types_json(types: &[BranchPrefix]) -> Value {
    json!(types
        .iter()
        .map(|t| json!({ "label": t.label, "prefix": t.prefix, "keywords": t.keywords }))
        .collect::<Vec<_>>())
}

fn block_save(repo: &Path) -> impl FnOnce() {
    // The settings writer creates this file before replacing settings.toml.
    let tmp = hyprlayer_core::repo_settings::settings_path(repo).with_extension("toml.tmp");
    std::fs::create_dir(&tmp).expect("block the temporary settings file");
    move || std::fs::remove_dir(&tmp).expect("unblock the temporary settings file")
}

#[test]
fn gpui_project_settings() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_project_settings", &sandbox);
    #[cfg(windows)]
    {
        j.alias(SETUP, SETUP_SH);
        j.alias(ARCHIVE, ARCHIVE_SH);
    }
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let gone = sandbox.fixture_repo("gone", &[("README.md", "# gone\n")]);
    let notes = sandbox.home.join("notes");
    std::fs::create_dir_all(&notes).expect("create a plain folder");
    std::fs::write(notes.join("notes.md"), "# notes\n").expect("write a note");
    let notes_path = notes.display().to_string();
    j.alias(&notes_path, "$FOLDER");

    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    j.alias(&project, "$PROJECT");
    let gone_path = io.handle().block_on(async {
        let view = j
            .call(
                &client,
                Request::ImportProject {
                    path: sandbox.as_given(&gone).display().to_string(),
                    branch: None,
                    directory_name: None,
                    thoughts_dir: None,
                    profile: None,
                    bootstrap_user: None,
                },
            )
            .await
            .expect("import_project");
        text(&view, "/path")
    });
    j.alias(&gone_path, "$GONE");
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1440.0, 1500.0);
    shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && painted(d, "projects")
    });
    let picked = notes_path.clone();
    shell.nav(move |n, window, cx| n.import_project(picked, window, cx));
    shell.wait(SETTLE, |d| {
        d["shell"]["route"]["project"] == json!(notes_path)
    });

    j.step("the opener shows a git project's files, branch types, scripts and health");
    open(&mut shell, &project);
    let sections = ["detail", "files", "types", "scripts", "health"];
    let (loaded, d) = shell.wait(SETTLE, |d| sections.iter().all(|s| ready(d, s)));
    let order = nav_order(&mut shell);
    j.guard(
        "every section loads under the project's name, the list runs Scripts to Backend health, and the body opens on Scripts alone",
        loaded
            && ps(&d)["title"] == json!("Project settings: demo")
            && ps(&d)["subtitle"] == json!(project)
            && ps(&d)["detail"]["gitBacked"] == json!(true)
            && ps(&d)["section"] == json!("scripts")
            && painted_sections(&d) == ["scripts"]
            && order == PAGES.map(|(id, _)| id),
        json!({
            "order": order,
            "section": ps(&d)["section"],
            "painted": painted_sections(&d),
            "title": ps(&d)["title"],
            "states": sections.iter().map(|s| (s.to_string(), ps(&d)[s]["state"].clone())).collect::<serde_json::Map<_, _>>(),
            "storage": ps(&d)["detail"]["storage"],
            "patterns": ps(&d)["files"]["patterns"],
            "source": ps(&d)["types"]["source"],
            "health": ps(&d)["health"]["checks"].as_array().map(|c| c.iter().map(|c| json!([c["id"], c["status"]])).collect::<Vec<_>>()),
        }),
    );

    j.step("selecting a section in the list shows only that section");
    let selected: Vec<Value> = PAGES
        .iter()
        .rev()
        .map(|(id, _)| {
            let shown = show(&mut shell, id);
            let d = shell.dump();
            json!({
                "page": id,
                "shown": shown,
                "section": ps(&d)["section"],
                "painted": painted_sections(&d),
            })
        })
        .collect();
    let health_checks_painted = {
        show(&mut shell, "health");
        let (painted_checks, _) = shell.wait(SETTLE, |d| {
            painted(d, "psettings-run-checks") && painted(d, "psettings-health:thoughts.symlinks")
        });
        painted_checks
    };
    j.guard(
        "each entry selects its section, and the body paints that one and no other",
        selected.iter().all(|s| {
            s["shown"] == json!(true)
                && s["section"] == s["page"]
                && s["painted"] == json!([s["page"]])
        }) && health_checks_painted,
        json!({ "selected": selected }),
    );

    j.step(
        "the Lead section sets the project's harness and Remote Control on the dock's own state",
    );
    let lead_shown = show(&mut shell, "lead");
    let d = shell.dump();
    let leads = |io: &Io, client: &RpcClient, path: &str| {
        io.handle()
            .block_on(client.list_leads())
            .unwrap_or_default()
            .into_iter()
            .find(|l| l.project_path == path)
    };
    let lead_painted = lead_shown
        && painted(&d, "psettings-lead:harness:default")
        && painted(&d, "psettings-lead:remote")
        && painted(&d, "psettings-lead:open-rules");
    shell.click("psettings-lead:harness:codex");
    let (codex, d) = shell.wait(SETTLE, |d| {
        ps(d)["lead"]["harness"] == json!("codex") && ps(d)["lead"]["saving"] == json!(false)
    });
    let on_codex = leads(&io, &client, &project).map(|l| l.harness.as_str());
    shell.click("psettings-lead:harness:default");
    let (followed, d2) = shell.wait(SETTLE, |d| {
        ps(d)["lead"]["harness"].is_null() && ps(d)["lead"]["saving"] == json!(false)
    });
    let on_default = leads(&io, &client, &project).map(|l| l.harness.as_str());
    shell.click("psettings-lead:remote");
    let (remote, _) = shell.wait(SETTLE, |d| {
        ps(d)["lead"]["remoteControl"] == json!(true) && ps(d)["lead"]["saving"] == json!(false)
    });
    let remembered = leads(&io, &client, &project).map(|l| l.remote_control);
    shell.click("psettings-lead:remote");
    let (off, _) = shell.wait(SETTLE, |d| ps(d)["lead"]["remoteControl"] == json!(false));
    j.guard(
        "Codex, then Default, and Remote Control on then off, each reach the server's Lead view",
        lead_painted
            && codex
            && followed
            && remote
            && off
            && on_codex == Some("codex")
            && on_default == Some("claude")
            && remembered == Some(true),
        json!({
            "painted": lead_painted,
            "picked": ps(&d)["lead"]["harness"],
            "global": ps(&d2)["lead"]["globalHarness"],
            "serverOnCodex": on_codex,
            "serverOnDefault": on_default,
            "serverRemote": remembered,
        }),
    );

    let scope = |io: &Io, client: &RpcClient, path: &str| {
        io.handle()
            .block_on(client.get_app_settings())
            .ok()
            .and_then(|s| s.agent_control.lead().projects.get(path).copied())
    };
    let before = ps(&shell
        .wait(SETTLE, |d| ps(d)["lead"]["followsRulesFile"].is_boolean())
        .1)["lead"]["followsRulesFile"]
        .clone();
    shell.click("psettings-lead:rules-file");
    let (followed_file, _) =
        shell.wait(SETTLE, |d| ps(d)["lead"]["followsRulesFile"] == json!(true));
    let on = scope(&io, &client, &project);
    shell.click("psettings-lead:rules-file");
    let (inherit_only, _) = shell.wait(SETTLE, |d| {
        ps(d)["lead"]["followsRulesFile"] == json!(false)
    });
    let off = scope(&io, &client, &project);
    j.guard(
        "the rules-file switch starts off and stores inherit_and_file, then inherit_only, for the project",
        before == json!(false)
            && followed_file
            && inherit_only
            && on == Some(LeadRuleScope::InheritAndFile)
            && off == Some(LeadRuleScope::InheritOnly),
        json!({ "before": before, "on": on, "off": off }),
    );

    j.step("Open file toasts while the project has no rules file, then opens the one it gets");
    let rules = Path::new(&project).join(".claude/agents/lead-engineer.md");
    let opens = |d: &Value| {
        d["effects"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["op"] == "openPath" && e["path"] == json!(rules))
            .count()
    };
    shell.click("psettings-lead:open-rules");
    let (toasted, d) = shell.wait(SETTLE, |d| {
        d["shell"]["toast"]["message"] == "Couldn't open the file"
    });
    let missing_toast = d["shell"]["toast"].clone();
    let opened_missing = opens(&d);
    std::fs::create_dir_all(rules.parent().expect("the agents dir")).expect("make the agents dir");
    std::fs::write(&rules, "# Lead rules\n").expect("write the rules file");
    shell.click("psettings-lead:open-rules");
    let (opened, _) = shell.wait(SETTLE, |d| opens(d) == 1);
    std::fs::remove_file(&rules).expect("remove the rules file");
    j.guard(
        "no file: the toast says so and nothing opens; with the file: one open for that path",
        toasted && opened_missing == 0 && opened,
        json!({ "toast": missing_toast, "openedWithFile": opened }),
    );

    j.step("a pattern added with Enter, one with the button, and one removed");
    let files_shown = show(&mut shell, "files");
    fill(&mut shell, "psettings-pattern-input", ".env");
    shell.key("enter");
    let (first, d1) = shell.wait(SETTLE, |d| {
        ps(d)["files"]["patterns"] == json!([".env"]) && ps(d)["files"]["saving"] == json!(false)
    });
    fill(&mut shell, "psettings-pattern-input", "certs/");
    shell.click("psettings-pattern-add");
    let (second, _) = shell.wait(SETTLE, |d| {
        ps(d)["files"]["patterns"] == json!([".env", "certs/"])
            && ps(d)["files"]["saving"] == json!(false)
    });
    shell.click("psettings-pattern-remove:0");
    let (removed, _) = shell.wait(SETTLE, |d| {
        ps(d)["files"]["patterns"] == json!(["certs/"]) && ps(d)["files"]["saving"] == json!(false)
    });
    let stored = files(&io, &client, &project);
    j.guard(
        "the input empties after each add, and the server keeps only certs/",
        files_shown
            && first
            && second
            && removed
            && ps(&d1)["files"]["draft"] == json!("")
            && stored == ["certs/"],
        json!({ "stored": stored, "draft": ps(&d1)["files"]["draft"] }),
    );

    j.step("a repo branch type added, then its prefix edited and committed with Enter");
    let types_shown = show(&mut shell, "branches");
    shell.click("psettings-types:add");
    let (adding, _) = shell.wait(SETTLE, |d| painted(d, "psettings-types:new:label"));
    fill(&mut shell, "psettings-types:new:label", "Bug fix");
    fill(&mut shell, "psettings-types:new:prefix", "fix/");
    fill(&mut shell, "psettings-types:new:keywords", "Bug, crash");
    shell.click("psettings-types:new:confirm");
    // The save's answer brings the list; only the re-read after it brings the source.
    let added = |d: &Value| {
        ps(d)["types"]["repo"]
            == json!([{ "label": "Bug fix", "prefix": "fix/", "keywords": ["bug", "crash"] }])
            && ps(d)["types"]["saving"] == json!(false)
            && ps(d)["types"]["source"] == json!("repo")
    };
    let (saved, d) = shell.wait(SETTLE, added);
    let stored = repo_types(&io, &client, &project);
    j.guard(
        "the server stores the trimmed, lowercased type and reports the repo as its source",
        types_shown
            && adding
            && saved
            && stored.len() == 1
            && stored[0].prefix == "fix/"
            && stored[0].keywords == ["bug", "crash"]
            && ps(&d)["types"]["source"] == json!("repo"),
        json!({ "stored": types_json(&stored), "source": ps(&d)["types"]["source"] }),
    );
    shell.click("psettings-types:0:edit");
    let (editing, _) = shell.wait(SETTLE, |d| painted(d, "psettings-types:0:prefix"));
    fill(&mut shell, "psettings-types:0:prefix", "bugfix/");
    shell.key("enter");
    let (edited, d) = shell.wait(SETTLE, |d| {
        ps(d)["types"]["repo"][0]["prefix"] == json!("bugfix/")
            && ps(d)["types"]["editor"]["editing"].is_null()
    });
    let stored = repo_types(&io, &client, &project);
    j.guard(
        "Enter saves the edit and closes the row",
        editing && edited && stored.first().map(|t| t.prefix.as_str()) == Some("bugfix/"),
        json!({ "stored": types_json(&stored), "editing": ps(&d)["types"]["editor"]["editing"] }),
    );

    j.step("an invalid prefix shows the validation error and saves nothing");
    shell.click("psettings-types:0:edit");
    shell.wait(SETTLE, |d| painted(d, "psettings-types:0:prefix"));
    fill(&mut shell, "psettings-types:0:prefix", "-bad");
    shell.key("enter");
    let (refused, d) = shell.wait(SETTLE, |d| painted(d, "psettings-types:0:error"));
    let stored = repo_types(&io, &client, &project);
    j.guard(
        "the row stays open with Tauri's message, and the server keeps bugfix/",
        refused
            && ps(&d)["types"]["editor"]["editing"]["index"] == json!(0)
            && ps(&d)["types"]["editor"]["errors"][0]["prefix"]
                == json!("Prefix must not start with '-'.")
            && stored.first().map(|t| t.prefix.as_str()) == Some("bugfix/"),
        json!({
            "error": ps(&d)["types"]["editor"]["errors"][0],
            "stored": types_json(&stored),
        }),
    );
    fill(&mut shell, "psettings-types:0:prefix", "bugfix/");
    shell.key("enter");
    let (fixed, _) = shell.wait(SETTLE, |d| ps(d)["types"]["editor"]["editing"].is_null());

    j.step("Escape still closes the dialog once the row's fields are gone");
    let closed = close(&mut shell);
    j.guard(
        "the fixed row closes on Enter, and Escape then closes the dialog",
        fixed && closed,
        json!({ "rowClosed": fixed, "dialogClosed": closed }),
    );
    open(&mut shell, &project);
    shell.wait(SETTLE, |d| ready(d, "scripts"));

    j.step("a script typed autosaves after the pause");
    let scripts_shown = show(&mut shell, "scripts");
    fill(&mut shell, "psettings-script:setup", SETUP);
    let (autosaved, d) = shell.wait(SETTLE, |d| {
        ps(d)["scripts"]["saved"]["setup"] == json!(SETUP)
            && ps(d)["scripts"]["status"] == json!("saved")
    });
    let stored = scripts(&io, &client, &project);
    j.guard(
        "the debounce sends it and the header reads Saved",
        scripts_shown && autosaved && stored.setup == SETUP,
        json!({ "setup": stored.setup, "status": ps(&d)["scripts"]["status"] }),
    );

    j.step("Enter in a script types a newline, and each line past three adds a row");
    let height = |shell: &mut Shell| {
        shell
            .bounds_of("psettings-script:run")
            .map_or(0.0, |b| f32::from(b.size.height))
    };
    let before = height(&mut shell);
    shell.click("psettings-script:run");
    for (n, line) in RUN_LINES.iter().enumerate() {
        if n > 0 {
            shell.key("enter");
        }
        shell.type_text(line);
    }
    let run = RUN_LINES.join("\n");
    let (saved, d) = shell.wait(SETTLE, |d| {
        ps(d)["scripts"]["saved"]["run"] == json!(run)
            && ps(d)["scripts"]["status"] == json!("saved")
    });
    let grown = height(&mut shell) - before;
    let stored = scripts(&io, &client, &project);
    j.guard(
        "the four lines save as typed, the dialog stays open, and the editor is one row taller",
        saved && !ps(&d).is_null() && stored.run == run && grown == 22.0,
        json!({ "run": stored.run, "grown": grown }),
    );

    j.step("a script typed then closed at once is flushed on close");
    fill(&mut shell, "psettings-script:archive", ARCHIVE);
    let typed = ps(&shell.dump())["scripts"]["draft"]["archive"] == json!(ARCHIVE);
    let closed = close(&mut shell);
    let deadline = Instant::now() + SETTLE;
    let flushed = loop {
        let s = scripts(&io, &client, &project);
        if s.archive == ARCHIVE || Instant::now() > deadline {
            break s;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    j.guard(
        "Escape closes the dialog before the autosave, and the server still gets the script",
        typed && closed && flushed.archive == ARCHIVE && flushed.setup == SETUP,
        json!({ "archive": flushed.archive, "setup": flushed.setup }),
    );

    j.step("the saved scripts run: setup on create, archive before archive");
    open(&mut shell, &project);
    let (reopened, d) = shell.wait(SETTLE, |d| ready(d, "scripts"));
    let shown = ps(&d)["scripts"]["draft"].clone();
    let reclosed = close(&mut shell);
    let ws = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Script check"));
    let id = text(&ws, "/item/id");
    let setup_marker = sandbox.home.join("e2e-setup-ran");
    let archive_marker = sandbox.home.join("e2e-archive-ran");
    let wait_for = |path: &Path| {
        let deadline = Instant::now() + SETTLE;
        while !path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        path.exists()
    };
    let setup_ran = wait_for(&setup_marker);
    let archived = io.handle().block_on(async {
        j.call(
            &client,
            Request::ArchiveWorkstream {
                id: id.clone(),
                skip_scripts: false,
            },
        )
        .await
        .is_ok()
    });
    let archive_ran = wait_for(&archive_marker);
    j.guard(
        "the reopened dialog shows both scripts, and both ran",
        reopened
            && reclosed
            && shown["setup"] == json!(SETUP)
            && shown["archive"] == json!(ARCHIVE)
            && setup_ran
            && archived
            && archive_ran,
        json!({ "setupRan": setup_ran, "archiveRan": archive_ran, "archived": archived, "closed": reclosed }),
    );

    j.step("Run checks re-reads backend health");
    open(&mut shell, &project);
    let (healthy, d) = shell.wait(SETTLE, |d| {
        ready(d, "health") && ps(d)["health"]["checking"] == json!(false)
    });
    let runs = ps(&d)["health"]["runs"].as_u64().unwrap_or(0);
    let health_shown = show(&mut shell, "health");
    shell.click("psettings-run-checks");
    let (rechecked, d) = shell.wait(SETTLE, |d| {
        ps(d)["health"]["runs"].as_u64() == Some(runs + 1)
            && ps(d)["health"]["checking"] == json!(false)
            && painted(d, "psettings-health:thoughts.symlinks")
    });
    let checks: Vec<String> = ps(&d)["health"]["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["id"].as_str().map(str::to_string))
        .collect();
    j.guard(
        "the button runs the checks once more, and each result paints",
        healthy
            && health_shown
            && rechecked
            && !checks.is_empty()
            && checks
                .iter()
                .all(|id| painted(&d, &format!("psettings-health:{id}"))),
        json!({ "checks": checks, "loaded": healthy, "rechecked": rechecked, "runs": ps(&d)["health"]["runs"] }),
    );

    j.step("a save the server refuses shows a dismissable error and keeps the list");
    let files_shown = show(&mut shell, "files");
    let unblock_save = block_save(Path::new(&project));
    fill(&mut shell, "psettings-pattern-input", "secrets.json");
    shell.key("enter");
    let (failed, d) = shell.wait(SETTLE, |d| {
        ps(d)["files"]["saveError"].is_string() && ps(d)["files"]["saving"] == json!(false)
    });
    let stored = files(&io, &client, &project);
    let noted = painted(&d, "psettings-files-save-error");
    let patterns = ps(&d)["files"]["patterns"].clone();
    shell.click("psettings-files-save-error:dismiss");
    let (dismissed, _) = shell.wait(SETTLE, |d| {
        ps(d)["files"]["saveError"].is_null() && !painted(d, "psettings-files-save-error")
    });
    unblock_save();
    j.guard(
        "the blocked write fails; the note shows, then dismisses",
        files_shown
            && failed
            && noted
            && dismissed
            && stored == ["certs/"]
            && patterns == json!(["certs/"]),
        json!({ "stored": stored, "patterns": patterns }),
    );

    j.step("a branch type committed unchanged is saved again, as Tauri's editor does");
    let types_shown = show(&mut shell, "branches");
    let unblock_save = block_save(Path::new(&project));
    shell.click("psettings-types:0:edit");
    let (editing, _) = shell.wait(SETTLE, |d| painted(d, "psettings-types:0:prefix"));
    shell.click("psettings-types:0:prefix");
    shell.key("enter");
    let (sent, d) = shell.wait(SETTLE, |d| {
        ps(d)["types"]["saveError"].is_string() && painted(d, "psettings-types-save-error")
    });
    let closed_row = ps(&d)["types"]["editor"]["editing"].is_null();
    shell.click("psettings-types-save-error:dismiss");
    shell.wait(SETTLE, |d| ps(d)["types"]["saveError"].is_null());
    unblock_save();
    j.guard(
        "Enter on an unchanged row sends the list, so the blocked write fails",
        types_shown && editing && sent && closed_row,
        json!({ "sent": sent, "rowClosed": closed_row }),
    );

    j.step("a refused script save shows its note, not Saving…, and close sends the edit again");
    const KEPT: &str = "echo kept";
    let scripts_shown = show(&mut shell, "scripts");
    let unblock_save = block_save(Path::new(&project));
    fill(&mut shell, "psettings-script:run", KEPT);
    let (refused, d) = shell.wait(SETTLE, |d| ps(d)["scripts"]["saveError"].is_string());
    let status = ps(&d)["scripts"]["status"].clone();
    let rearmed = ps(&d)["scripts"]["pending"] == json!(true);
    let noted = painted(&d, "psettings-scripts-save-error");
    unblock_save();
    let closed = close(&mut shell);
    let deadline = Instant::now() + SETTLE;
    let kept = loop {
        let s = scripts(&io, &client, &project);
        if s.run == KEPT || Instant::now() > deadline {
            break s;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    j.guard(
        "the note replaces the status, the draft stays armed, and the server gets it on close",
        scripts_shown
            && refused
            && noted
            && status.is_null()
            && rearmed
            && closed
            && kept.run == KEPT,
        json!({ "status": status, "rearmed": rearmed, "run": kept.run }),
    );

    j.step("closing hands focus back to the field it took it from");
    shell.click(&format!("projects:{project}"));
    let (dock, _) = shell.wait(SETTLE, |d| d["shell"]["lead"]["ask"].is_string());
    shell.nav(|n, window, cx| {
        if let Some((_, a)) = &n.lead_ask {
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
    open(&mut shell, &project);
    let (shown, _) = shell.wait(SETTLE, |d| ready(d, "detail") && ready(d, "scripts"));
    let closed = close(&mut shell);
    shell.type_text("after close");
    let (landed, d) = shell.wait(SETTLE, |d| {
        d["shell"]["lead"]["ask"] == json!("after close")
    });
    j.guard(
        "text typed after Escape lands in the Lead's ask field",
        dock && shown && closed && landed,
        json!({ "ask": d["shell"]["lead"]["ask"] }),
    );

    j.step("a plain folder hides the git-only sections");
    open(&mut shell, &notes.display().to_string());
    let (folder, d) = shell.wait(SETTLE, |d| {
        ready(d, "detail") && ready(d, "scripts") && ready(d, "health")
    });
    let listed: Vec<&str> = PAGES
        .iter()
        .map(|(id, _)| *id)
        .filter(|id| painted(&d, &format!("psettings-nav:{id}")))
        .collect();
    let order = nav_order(&mut shell);
    let opened_on_scripts = ps(&d)["section"] == json!("scripts");
    j.guard(
        "no Lead, worktree files or branch types in the list, and the body opens on Scripts",
        folder
            && ps(&d)["detail"]["gitBacked"] == json!(false)
            && ps(&d)["files"].is_null()
            && ps(&d)["types"].is_null()
            && listed == ["scripts", "health"]
            && order == ["scripts", "health"]
            && opened_on_scripts
            && ps(&d)["detail"]["storage"] == json!("local folder"),
        json!({
            "listed": listed,
            "storage": ps(&d)["detail"]["storage"],
            "health": ps(&d)["health"]["checks"].as_array().map(|c| c.iter().map(|c| json!([c["id"], c["status"]])).collect::<Vec<_>>()),
        }),
    );
    close(&mut shell);

    j.step("a project whose folder is gone, and a path that is no project, show the page error");
    std::fs::remove_dir_all(&gone).expect("remove the gone project's folder");
    open(&mut shell, &gone_path);
    let (moved, d) = shell.wait(SETTLE, |d| ps(d)["detail"]["state"] == json!("failed"));
    j.guard(
        "the moved project's settings show its error in place of the sections",
        moved && painted(&d, "psettings-error") && !painted(&d, "psettings-scripts"),
        json!({ "error": ps(&d)["detail"]["error"].is_string() }),
    );
    close(&mut shell);
    let nowhere = sandbox.home.join("nowhere").display().to_string();
    open(&mut shell, &nowhere);
    let (missing, d) = shell.wait(SETTLE, |d| ps(d)["detail"]["state"] == json!("failed"));
    j.guard(
        "an unregistered path reads as no project mapped there",
        missing
            && painted(&d, "psettings-error")
            && ps(&d)["detail"]["error"]
                .as_str()
                .is_some_and(|e| e.starts_with("No hyprlayer project is mapped at")),
        json!({ "error": ps(&d)["detail"]["error"].as_str().map(|e| e.replace(&nowhere, "$NOWHERE")) }),
    );

    shell.quit();
    j.finish();
}
